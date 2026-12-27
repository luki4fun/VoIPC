// Android builds leave out the desktop's capture, SDK and hotkey paths, so the
// state and helpers only those read are unused there. Desktop builds still
// report any code that is dead everywhere.
#![cfg_attr(target_os = "android", allow(dead_code))]

// The audio engine and the wire describe one voice format in two crates.
const _: () = {
    use l4f_audio::format as audio;
    use voipc_protocol::voice as wire;
    assert!(audio::OPUS_SAMPLE_RATE == wire::OPUS_SAMPLE_RATE);
    assert!(audio::OPUS_FRAME_SIZE == wire::OPUS_FRAME_SIZE);
    assert!(audio::OPUS_BITRATE == wire::OPUS_BITRATE);
    assert!(audio::OPUS_CBR_PACKET_BYTES == wire::OPUS_CBR_PACKET_BYTES);
    assert!(l4f_audio::encoder::LOSSY_PERMILLE == wire::VOICE_LOSSY_PERMILLE);
};

mod account;
mod app_log;
mod app_state;
mod camera_capture;
mod camera_preview;
mod camera_test;
mod chat_history;
mod commands;
mod config;
mod crypto;
mod device_tests;
mod edge_view;
mod emote_sources;
mod emotes;
mod files;
mod gk_local;
mod gk_net;
mod global_keys;
mod http1;
mod import;
#[cfg(not(target_os = "android"))]
mod main_window;
mod media;
mod mumblelink;
mod native_confirm;
mod network;
mod perf_check;
mod problem_report;
mod screenshare;
#[cfg(not(target_os = "android"))]
mod sdk;
mod storage_trouble;
mod tones;
mod transport;
#[cfg(not(target_os = "android"))]
mod tray;
mod updater;
#[cfg(test)]
mod upgrade_fixtures;
mod view_queue;
mod view_timing;

use app_state::AppState;
use tauri::Manager;

/// Whether a window of ours may go to `url`: never a file on this device.
fn page_may_open(url: &tauri::Url) -> bool {
    url.scheme() != "file"
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // WebKitGTK's DMA-BUF renderer crashes the Wayland connection on NVIDIA
    // ("Gdk Error 71 (Protocol error) dispatching to Wayland display").
    // Disable it unless the user explicitly set the variable themselves.
    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }

    // The console as before, and the kept copy the problem report carries (app_log.rs)
    app_log::init();

    // The codec every call runs through: one pinned libopus, linked
    // statically (1.15.0). Before, a stale target directory or a build host
    // with its own libopus could put another one in without a word.
    if l4f_audio::libopus::is_pinned() {
        tracing::info!("Opus codec: {}", l4f_audio::libopus::version());
    } else {
        tracing::error!(
            "Opus codec: {}, but this build pins {}: calls will not sound like a release build",
            l4f_audio::libopus::version(),
            l4f_audio::libopus::pinned()
        );
    }

    // A binary built with a bare `cargo build` has no embedded front end: the
    // window loads `devUrl` (the Vite dev server) instead, and with no dev
    // server running it shows nothing but "Could not connect to localhost:
    // Connection refused" — which looks like a broken app rather than a build
    // that was never finished. `npm run build` (and `npm run dev`, which starts
    // the dev server) pass the feature that embeds the UI.
    #[cfg(all(dev, not(target_os = "android")))]
    tracing::warn!(
        "built without `tauri/custom-protocol`: this binary loads the UI from the Vite dev \
         server, not from itself. Run `npm run dev` (with the dev server) or build with \
         `npm run build` — otherwise the window will say \"Connection refused\"."
    );

    let builder = tauri::Builder::default();
    // The first plugin: a second start ends here, before it opens anything of ours
    #[cfg(not(target_os = "android"))]
    let builder = builder.plugin(one_instance());
    let builder = builder
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        // A file dropped where the page does not take it would have the
        // WebView open it in place of the app, mid-call: since 1.3 drops go
        // to the page (`dragDropEnabled: false`). Nothing of ours is a file
        // page (R3-07).
        .plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("no-file-pages")
                .on_navigation(|_, url| page_may_open(url))
                .build(),
        )
        // A watched share's frames, and each camera tile's, as bytes, for a WebView that decodes
        // them (1.13, cameras 1.17)
        .register_asynchronous_uri_scheme_protocol(view_queue::SCHEME, |_, request, responder| {
            tauri::async_runtime::spawn(async move {
                responder.respond(view_queue::serve(request).await);
            });
        });
    // No `updater:*` capability: the page reaches it only through updater.rs
    #[cfg(not(target_os = "android"))]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    builder
        .manage(AppState::new())
        .manage(camera_test::CameraTest::default())
        .setup(|app| {
            // On Android, dirs::config_dir() returns None (no $HOME env var).
            // Use Tauri's app_data_dir() which resolves to the app's private files dir.
            #[cfg(target_os = "android")]
            {
                let data_dir = app.path().app_data_dir()
                    .expect("failed to resolve Android app data directory");
                config::init_data_dir(data_dir);
                // The kept log held its lines in memory until now
                app_log::keep_in(&config::data_dir());
            }

            // Load persistent config
            let mut cfg = config::load_config();
            // No archive keeps the keys to what the file cache holds
            if cfg.chat_history_disabled {
                files::cache_wipe();
            }
            #[cfg(target_os = "android")]
            files::save_out_wipe();

            // Auto-migrate: if user has an existing file at the default path but no
            // chat_history_path configured, persist the default path into the config.
            if cfg.chat_history_path.is_none() {
                let default_path = config::default_chat_history_path();
                if default_path.exists() {
                    {
                        if matches!(crypto::file_kind(&default_path), crypto::FileKind::Ours(_) | crypto::FileKind::Newer) {
                            cfg.chat_history_path =
                                Some(default_path.to_string_lossy().to_string());
                            if let Err(e) = config::save_config(&cfg) {
                                tracing::warn!("Failed to save config: {e}");
                            }
                            tracing::info!(
                                "Auto-configured chat_history_path to default location"
                            );
                        }
                    }
                }
            }

            // Resolve chat history path from config and store in ChatState
            let file_path = config::resolve_chat_history_path(&cfg);
            {
                let state = app.state::<AppState>();
                let mut chat = state.chat.blocking_write();
                chat.file_path = file_path;
            }

            // Apply config to app state
            {
                let state = app.state::<AppState>();

                // What every connection reads live
                state.seed_shared(&cfg);
                state.input_gain.store(
                    cfg.input_gain.clamp(0.0, 4.0).to_bits(),
                    std::sync::atomic::Ordering::Relaxed,
                );
                state.sender_lane.store(
                    l4f_audio::spatial::effect_from_str(&cfg.mic_effect) as u32
                        | (cfg.mic_muffle as u32) << 8
                        | (cfg.mic_reverb as u32) << 16
                        | (cfg.mic_water as u32) << 24,
                    std::sync::atomic::Ordering::Relaxed,
                );
                // Hydrate the optional global mute/deafen hotkeys
                *state.mute_binding.write().unwrap() = cfg
                    .mute_key
                    .as_deref()
                    .and_then(crate::global_keys::parse_ptt_binding);
                *state.deafen_binding.write().unwrap() = cfg
                    .deafen_key
                    .as_deref()
                    .and_then(crate::global_keys::parse_ptt_binding);

                // Apply PTT binding
                if let Some(binding) = crate::global_keys::parse_ptt_binding(&cfg.ptt_key) {
                    *state.ptt_binding.write().unwrap() = binding;
                }
                state
                    .ptt_hold_mode
                    .store(cfg.ptt_hold_mode, std::sync::atomic::Ordering::Relaxed);

                // Store loaded config
                *state.config() = cfg;

                tracing::info!("Loaded user config from {}", config::config_path().display());
            }

            // Spawn background task to periodically flush dirty chat state to disk
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(5));
                loop {
                    interval.tick().await;
                    let state = handle.state::<AppState>();
                    let history = chat_history::flush_chat_to_disk(&state).await;
                    storage_trouble::look(&handle, history);
                }
            });

            // Spawn global key listener for PTT that works even when unfocused.
            // Linux: evdev (reads /dev/input directly — works on X11 + Wayland), else X11
            // Windows: our own keyboard hook
            // Keys are NOT consumed — they still propagate to all other applications.
            global_keys::spawn_listener(
                app.handle().clone(),
                app.state::<AppState>().ptt_binding.clone(),
                app.state::<AppState>().ptt_hold_mode.clone(),
                app.state::<AppState>().mute_binding.clone(),
                app.state::<AppState>().deafen_binding.clone(),
            );

            // Game SDK: idle until the user enables it in Settings
            #[cfg(not(target_os = "android"))]
            sdk::spawn(app.handle().clone());
            // The other way a game can say where the player is: a block of
            // shared memory Guild Wars 2 and a few others write natively.
            mumblelink::spawn(app.handle().clone());
            // Updates: NSIS and AppImage builds only, once a day (updater.rs)
            #[cfg(not(target_os = "android"))]
            {
                app.manage(updater::Updates::default());
                updater::start(app.handle().clone());
            }

            // System tray: closing the window hides to tray (call keeps
            // running); Quit in the tray menu actually exits.
            #[cfg(not(target_os = "android"))]
            {
                use tauri::menu::{Menu, MenuItem};
                use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
                use tauri::Emitter as _;

                fn toggle_main_window(app: &tauri::AppHandle) {
                    if let Some(window) = app.get_webview_window("main") {
                        if window.is_visible().unwrap_or(false) {
                            let _ = window.hide();
                            // Gone to the tray: our camera goes off (privacy rule 3), and a
                            // camera test ends
                            network::camera::main_window_hidden(app);
                            camera_test::window_hidden(app);
                            // Its page watches cameras only while it is on screen
                            main_window::changed(app);
                        } else {
                            main_window::raise(app);
                        }
                    }
                }

                let build_tray = || -> tauri::Result<()> {
                    let show = MenuItem::with_id(app, "show", "Show / Hide", true, None::<&str>)?;
                    let mute = MenuItem::with_id(app, "mute", "Toggle Mute", true, None::<&str>)?;
                    let deafen =
                        MenuItem::with_id(app, "deafen", "Toggle Deafen", true, None::<&str>)?;
                    let quit = MenuItem::with_id(app, "quit", "Quit VoIPC", true, None::<&str>)?;
                    let menu = Menu::with_items(app, &[&show, &mute, &deafen, &quit])?;

                    let mut tray = TrayIconBuilder::with_id("voipc-tray")
                        .menu(&menu)
                        .show_menu_on_left_click(false)
                        .tooltip("VoIPC")
                        .on_menu_event(|app, event| match event.id.as_ref() {
                            "show" => toggle_main_window(app),
                            // VoiceControls listens for these and runs its normal
                            // mute/deafen toggle path, keeping UI + server in sync
                            "mute" => {
                                let _ = app.emit("toggle-mute-request", ());
                            }
                            "deafen" => {
                                let _ = app.emit("toggle-deafen-request", ());
                            }
                            "quit" => request_quit(app),
                            _ => {}
                        })
                        .on_tray_icon_event(|tray, event| {
                            if let TrayIconEvent::Click {
                                button: MouseButton::Left,
                                button_state: MouseButtonState::Up,
                                ..
                            } = event
                            {
                                toggle_main_window(tray.app_handle());
                            }
                        });
                    if let Some(icon) = app.default_window_icon() {
                        tray = tray.icon(icon.clone());
                    }
                    tray.build(app)?;
                    Ok(())
                };

                // libappindicator-sys panics (not errs) when no appindicator
                // library is installed — catch it and run without a tray
                // instead of crashing on startup. Panic hook silenced around
                // the call so the missing-library case logs one warning, not
                // a full panic dump.
                let prev_hook = std::panic::take_hook();
                std::panic::set_hook(Box::new(|_| {}));
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(build_tray));
                std::panic::set_hook(prev_hook);
                match result {
                    Ok(Ok(())) => tray::built(),
                    Ok(Err(e)) => {
                        tracing::warn!("System tray unavailable ({e}) — running without tray; closing the window will quit")
                    }
                    Err(_) => tracing::warn!(
                        "System tray unavailable (libayatana-appindicator3/libappindicator3 not installed) — running without tray; closing the window will quit"
                    ),
                }
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            // Close-to-tray: only the main window's close, and only where a tray icon
            // brings the window back (tray.rs)
            #[cfg(not(target_os = "android"))]
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    api.prevent_close();
                    let window = window.clone();
                    tauri::async_runtime::spawn(async move { close_main_window(&window).await });
                }
            }
            // Minimized or restored (Windows: a resize to 0x0 and back; Linux: tao reports an
            // iconify as a move and a resize): the page hears whether its window is on screen
            #[cfg(not(target_os = "android"))]
            if matches!(
                event,
                tauri::WindowEvent::Resized(_)
                    | tauri::WindowEvent::Moved(_)
                    | tauri::WindowEvent::Focused(_)
            ) && window.label() == "main"
            {
                main_window::changed(window.app_handle());
            }
            // A push-to-talk key held in the window loses its key-up to the
            // window that takes focus (dive 6 F2, global_keys.rs)
            #[cfg(not(target_os = "android"))]
            if let tauri::WindowEvent::Focused(false) = event {
                if window.label() == "main" {
                    global_keys::window_lost_focus(window.app_handle());
                }
            }
            // The keyboard hook hears no key while one of our windows is in front
            #[cfg(target_os = "windows")]
            if let tauri::WindowEvent::Focused(true) = event {
                if window.label() == "main" {
                    global_keys::window_got_focus();
                } else {
                    global_keys::popout_got_focus(window.app_handle());
                }
            }
            #[cfg(target_os = "android")]
            let _ = (window, event);
        })
        .invoke_handler(tauri::generate_handler![
            commands::connect,
            account::account_totp,
            account::account_open_page,
            account::account_provider_ask,
            account::account_provider_answer,
            account::account_pair_look,
            account::account_pair_answer,
            account::account_pair_decline,
            account::account_provider_start,
            account::account_provider_unlink,
            account::account_password_change,
            account::account_recovery_key_new,
            account::account_totp_enable,
            account::account_leave,
            account::account_purge,
            account::account_delete,
            account::qr_svg,
            account::safety_number,
            account::forget_relay_id,
            account::account_set_prefs,
            account::account_block,
            account::account_enter,
            account::account_read_now,
            account::send_kept_dm,
            account::account_cancel,
            account::account_request,
            account::account_devices,
            account::forget_device,
            commands::disconnect,
            commands::disconnect_all,
            commands::join_channel,
            commands::leave_channel,
            crate::network::roster::join_text_channels,
            crate::network::roster::set_quiet,
            crate::network::roster::request_channel_page,
            crate::network::roster::request_lobby_page,
            crate::network::roster::lookup_users,
            crate::network::roster::watch_lobby,
            commands::set_metered,
            crate::network::e2e::key_job_answer,
            crate::network::roster::create_channel,
            crate::network::roster::set_channel_password,
            network::moderation::kick_user,
            crate::network::roster::request_channel_users,
            crate::network::roster::profiles_get,
            network::moderation::report_takers_get,
            crate::network::roster::profile_picture_get,
            crate::network::roster::send_invite,
            network::messaging::send_poke,
            commands::accept_invite,
            crate::network::roster::decline_invite,
            network::messaging::send_channel_message,
            network::messaging::send_direct_message,
            files::send_file,
            files::fetch_file,
            files::file_image,
            emotes::emote_image,
            emotes::emote_file,
            emotes::emote_cache_retain,
            emotes::prepare_emote,
            emotes::read_emote_pack,
            emotes::emote_add,
            emotes::emote_remove,
            emotes::emote_rename,
            emotes::emote_move,
            emotes::emote_seed,
            emotes::emote_cache_size,
            emotes::emote_missing,
            emotes::emote_cache_clear,
            emote_sources::fetch_emote_source,
            import::import_open,
            import::import_look,
            import::import_plan,
            import::import_run,
            import::import_stop,
            import::import_forget,
            import::import_move_post,
            emotes::emote_stickers,
            files::cancel_file,
            files::file_stage,
            files::reseed_file,
            files::forward_file,
            files::file_cache_list,
            files::file_cache_retain,
            files::file_cache_remove,
            files::set_file_cache_mb,
            files::save_file,
            crate::network::messaging::set_history_sharing,
            global_keys::set_help_hold_keys,
            network::messaging::request_channel_history,
            network::capture::start_transmit,
            network::capture::stop_transmit,
            network::capture::toggle_mute,
            network::capture::set_mute,
            network::capture::toggle_deafen,
            commands::ping,
            commands::get_input_devices,
            commands::get_output_devices,
            commands::set_input_device,
            commands::set_output_device,
            commands::set_volume,
            network::capture::set_input_gain,
            network::mixer::get_voice_stats,
            network::mixer::get_call_stats,
            network::share::report_view_timing,
            network::share::set_view_decoder,
            network::share::view_decoder_wanted,
            network::share::take_share_view,
            screenshare::control::share_again_known,
            screenshare::control::source_preview,
            screenshare::control::forget_share_again,
            network::share::view_fallback,
            global_keys::set_mute_key,
            global_keys::set_deafen_key,
            chat_history::set_chat_history_disabled,
            commands::set_ui_prefs,
            #[cfg(not(target_os = "android"))]
            main_window::raise_main_window,
            storage_trouble::storage_trouble,
            // Chat history (encrypted file)
            chat_history::get_chat_history_status,
            chat_history::unlock_chat_history,
            chat_history::create_chat_history,
            chat_history::move_chat_history_aside,
            chat_history::save_chat_messages,
            chat_history::log_read_saved,
            chat_history::clear_chat_history,
            chat_history::delete_chat_history,
            chat_history::browse_chat_history_directory,
            chat_history::set_chat_history_path,
            chat_history::check_path_status,
            // Screen share
            commands::get_platform,
            screenshare::control::enumerate_displays,
            screenshare::control::enumerate_windows,
            screenshare::control::start_screen_share,
            screenshare::control::stop_screen_share,
            screenshare::control::switch_screen_share_source,
            network::share::watch_screen_share,
            network::camera::camera_support,
            network::camera::camera_devices,
            network::camera::open_camera_preview,
            network::camera::close_camera_preview,
            camera_preview::set_own_picture_shown,
            #[cfg(target_os = "android")]
            camera_capture::set_screen_turn,
            camera_test::open_camera_test,
            camera_test::close_camera_test,
            network::camera::start_camera,
            network::camera::stop_camera,
            network::camera::get_camera_stats,
            network::camera_view::watch_cameras,
            network::camera_view::report_camera_view,
            network::camera_view::camera_view_fallback,
            perf_check::perf_check_encode,
            perf_check::perf_check_play,
            perf_check::perf_check_tiles,
            perf_check::perf_check_status,
            perf_check::perf_check_stop,
            perf_check::perf_check_webcam,
            network::share::stop_watching_screen_share,
            screenshare::control::start_screen_capture,
            screenshare::control::stop_screen_capture,
            screenshare::control::set_share_preview,
            screenshare::control::set_screen_share_codec,
            screenshare::control::toggle_screen_audio,
            screenshare::control::get_screen_audio_status,
            screenshare::control::get_screen_share_stats,
            // Global PTT key binding
            global_keys::set_ptt_key,
            global_keys::set_ptt_hold_mode,
            global_keys::global_keys_problem,
            // Voice activation
            network::capture::set_voice_mode,
            network::capture::set_vad_threshold,
            network::capture::get_audio_level,
            // Noise suppression
            network::capture::toggle_noise_suppression,
            // Per-user volume
            network::mixer::set_user_volume,
            network::mixer::get_user_volume,
            network::mixer::set_share_volume,
            network::mixer::share_sound_offset,
            // Audio effects
            network::mixer::set_user_fx,
            network::mixer::get_user_fx,
            network::mixer::get_source_levels,
            network::mixer::set_mic_fx,
            crate::network::roster::set_channel_proximity,
            crate::network::roster::set_channel_options,
            network::spatial::set_user_position,
            network::spatial::set_own_position,
            network::spatial::set_position_sync,
            network::spatial::clear_positions,
            network::spatial::set_spatial_setting,
            network::spatial::start_spatial_test,
            network::spatial::stop_spatial_test,
            commands::get_sdk_status,
            commands::set_sdk_config,
            // E2E Encryption
            commands::forget_server_pin,
            network::messaging::send_channel_history,
            // Moderation
            network::moderation::admin_login,
            network::moderation::admin_kick,
            network::moderation::admin_ban,
            network::moderation::admin_restrict,
            network::moderation::admin_unban,
            network::moderation::admin_ban_account,
            network::moderation::admin_list_bans,
            network::moderation::admin_load,
            network::moderation::admin_bans_page,
            // Persistent config
            commands::load_config,
            commands::save_connection_info,
            commands::save_server,
            commands::remove_server,
            commands::save_open_servers,
            device_tests::start_mic_test,
            device_tests::stop_mic_test,
            device_tests::start_output_test,
            device_tests::stop_output_test,
            network::capture::request_microphone,
            commands::set_audio_setup_version,
            commands::reset_config,
            commands::set_config_bool,
            commands::set_config_u32,
            // Notification sounds
            commands::play_notification_sound,
            commands::browse_sound_file,
            commands::set_sound_settings,
            commands::preview_sound,
            commands::preview_tone,
            commands::quit_app,
            network::share::open_share_popout,
            updater::updates_supported,
            updater::pending_update,
            updater::check_for_update,
            updater::open_download_page,
            updater::third_party_notices,
            updater::install_update,
            updater::set_check_updates,
            // The problem report (1.17): facts, the kept log, its issue page
            problem_report::problem_report_facts,
            problem_report::problem_report_log,
            problem_report::problem_report_crash,
            problem_report::problem_report_open_issue,
            problem_report::send::problem_report_inbox,
            problem_report::send::problem_report_send,
        ])
        .build(tauri::generate_context!())
        .map(|app| {
            app.run(|app, event| {
                // The 5 s flush loop dies with the runtime: write what it has
                // not written yet, or the last seconds of chat are lost (H4-09)
                if let tauri::RunEvent::Exit = event {
                    let state = app.state::<AppState>();
                    let flush = crate::chat_history::flush_chat_to_disk(&state);
                    if let Err(e) = tauri::async_runtime::block_on(flush) {
                        tracing::error!("the chat history was not written at the end: {e}");
                    }
                }
            })
        })
        .unwrap_or_else(|e| {
            tracing::error!("Tauri runtime failed: {e}");
            // A Windows app has no console: without a window of its own it just never appears
            #[cfg(not(target_os = "android"))]
            {
                eprintln!("Tauri runtime failed: {e}");
                rfd::MessageDialog::new()
                    .set_level(rfd::MessageLevel::Error)
                    .set_title("VoIPC could not start")
                    .set_description(format!(
                        "{e}\n\nPlease report this: https://github.com/luki4fun/voipc/issues"
                    ))
                    .show();
            }
        });
}

/// Quit once the front end has handed over the chat it has not saved yet: it
/// hears `quit-requested`, saves, and calls `quit_app`. One that does not
/// answer is not waited for long. Either way the servers hear it first
/// (`network::quit_all`, L-5).
#[cfg(not(target_os = "android"))]
fn request_quit(app: &tauri::AppHandle) {
    let _ = tauri::Emitter::emit(app, "quit-requested", ());
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        network::quit_all(&app.state::<AppState>(), &app).await;
        app.exit(0);
    });
}

/// The main window's X was pressed.
#[cfg(not(target_os = "android"))]
async fn close_main_window(window: &tauri::Window) {
    let app = window.app_handle();
    let in_call = app.state::<AppState>().voice_id().is_some();
    match tray::on_close(in_call).await {
        tray::OnClose::ToTray => {
            let _ = window.hide();
            // Our camera goes off, the call keeps running; a camera test ends
            network::camera::main_window_hidden(app);
            camera_test::window_hidden(app);
        }
        tray::OnClose::Minimize => {
            let _ = window.minimize();
            // A desktop without a taskbar (sway) leaves the window as it is: not without a word
            let _ = tauri::Emitter::emit(app, "close-kept-open", ());
        }
        // Closing the window is quitting: let the chat save first
        tray::OnClose::Quit => return request_quit(app),
    }
    main_window::changed(app);
}

/// One VoIPC per data folder: a second start raises the first one's window and ends. Two of them
/// overwrote each other's settings and history. (Windows has one data folder per user, and the
/// plugin's lock is per sign-in there.)
#[cfg(not(target_os = "android"))]
fn one_instance() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri_plugin_single_instance::Builder::new()
        .callback(|app, _, _| main_window::raise(app))
        .dbus_id(bus_name(&config::data_dir()))
        .build()
}

/// The name a VoIPC on this data folder holds on the session bus.
#[cfg(not(target_os = "android"))]
fn bus_name(data_dir: &std::path::Path) -> String {
    use std::fmt::Write;
    let digest = ring::digest::digest(
        &ring::digest::SHA256,
        data_dir.as_os_str().as_encoded_bytes(),
    );
    let mut name = "com.voipc.app.d".to_string();
    for byte in &digest.as_ref()[..8] {
        let _ = write!(name, "{byte:02x}");
    }
    name
}

#[cfg(test)]
mod tests {
    /// Two data folders are two VoIPCs (the test rigs run several on one session bus), and the name
    /// is one the bus takes.
    #[test]
    fn a_running_voipc_is_known_by_its_data_folder() {
        let name = |dir: &str| super::bus_name(std::path::Path::new(dir));
        assert_eq!(
            name("/home/me/.config/VoIPC"),
            name("/home/me/.config/VoIPC")
        );
        assert_ne!(name("/home/me/.config/VoIPC"), name("/tmp/rig/VoIPC"));
        let name = name("/home/me/.config/VoIPC");
        let last = name
            .strip_prefix("com.voipc.app.d")
            .expect("our own prefix");
        assert!(last.len() == 16 && last.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    /// R3-07: a dropped file is never opened in place of the app; the app's
    /// own pages (and the dev server's) are.
    #[test]
    fn a_window_never_goes_to_a_file_on_this_device() {
        let url = |u: &str| tauri::Url::parse(u).unwrap();
        assert!(!super::page_may_open(&url("file:///home/me/photo.jpg")));
        assert!(!super::page_may_open(&url("file:///C:/Users/me/a.pdf")));
        for ours in [
            "tauri://localhost/",
            "http://tauri.localhost/",
            "http://localhost:1420/",
        ] {
            assert!(super::page_may_open(&url(ours)), "{ours}");
        }
    }

    /// L-5: both ways out, the page's `quit_app` and the 3 s fallback beside it, tell the
    /// servers before the exit; a quit used to leave every session to the relay's idle
    /// timeout.
    #[test]
    fn every_quit_says_goodbye_to_the_servers_before_it_exits() {
        let quit = |src: &'static str, from: &str| {
            let at = src.find(from).expect(from);
            let body = &src[at..];
            let body = &body[..body.find("\n}\n").expect("the end of the fn")];
            let bye = body.find("network::quit_all(").unwrap_or(usize::MAX);
            let exit = body.find("app.exit(0)").expect("an exit");
            assert!(bye < exit, "{from} exits without telling the servers");
        };
        quit(include_str!("commands.rs"), "pub async fn quit_app(");
        quit(include_str!("lib.rs"), "fn request_quit(");
    }
}
