package com.voipc.app

import android.Manifest
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.content.res.Resources
import android.graphics.Color
import android.graphics.drawable.ColorDrawable
import android.media.AudioAttributes
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.AudioPlaybackConfiguration
import android.media.AudioRecordingConfiguration
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.provider.DocumentsContract
import android.provider.Settings
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.annotation.RequiresApi
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.Lifecycle
import org.json.JSONObject
import java.io.File

class MainActivity : TauriActivity() {

    companion object {
        private const val REQUEST_RECORD_AUDIO = 1001
        private const val REQUEST_POST_NOTIFICATIONS = 1002
        private const val REQUEST_BLUETOOTH_CONNECT = 1003
        private const val REQUEST_CAMERA = 1004

        /** Where the call's speaker/earpiece choice is kept between starts. */
        private const val AUDIO_PREFS = "voipc_audio"
        private const val PREF_SPEAKER = "speaker"
        private const val PREF_VOLUME_KEY = "volume_key_ptt"

        /** How often the audio mode is looked at while another app holds the focus. */
        private const val CALL_WATCH_MS = 1000L

        /**
         * Each palette's page background (--bg-primary in theme.ts) and
         * whether it is light. A copy, so the window can show it before the
         * page has loaded; an id this table does not know falls back to the
         * system's mode, as the page itself would.
         */
        private val PALETTE_BACKGROUNDS = mapOf(
            "voipc-night" to ("#1c1f24" to false),
            "voipc-day" to ("#ffffff" to true),
            "voipc-dark" to ("#1a1a2e" to false),
            "slate-dark" to ("#313338" to false),
            "slate-light" to ("#ffffff" to true),
            "amoled" to ("#000000" to false),
            // Renamed in 0.11 (theme.ts RENAMED_PALETTES)
            "discord-dark" to ("#313338" to false),
            "discord-light" to ("#ffffff" to true),
        )

        /** The splash for the next start, per palette (themes.xml Launch.*). */
        private val LAUNCH_THEMES = mapOf(
            "voipc-night" to R.style.Theme_voipc_client_Launch_voipc_night,
            "voipc-day" to R.style.Theme_voipc_client_Launch_voipc_day,
            "voipc-dark" to R.style.Theme_voipc_client_Launch_voipc_dark,
            "slate-dark" to R.style.Theme_voipc_client_Launch_slate_dark,
            "slate-light" to R.style.Theme_voipc_client_Launch_slate_light,
            "amoled" to R.style.Theme_voipc_client_Launch_amoled,
            "discord-dark" to R.style.Theme_voipc_client_Launch_slate_dark,
            "discord-light" to R.style.Theme_voipc_client_Launch_slate_light,
        )
    }

    /** The palette id somebody chose, from settings.json; null when none was. */
    private var chosenPalette: String? = null

    /**
     * What the window shows before the page paints, and which way round the
     * bar icons go: the stored palette's own background when somebody chose
     * one, else the system mode's default (VoIPC day or night, which is also
     * what values[-night]/colors.xml says). A dark palette on a phone in light
     * mode used to open on a second of white with white icons on it.
     * Null colour: keep the theme's window background.
     */
    private fun launchLook(): Pair<Int?, Boolean> {
        val systemLight = (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) !=
            Configuration.UI_MODE_NIGHT_YES
        val stored = try {
            // config::data_dir() is Tauri's app_data_dir(); look in both places
            // it can resolve to rather than depend on which one that is
            val file = listOf(File(filesDir, "settings.json"), File(dataDir, "settings.json"))
                .firstOrNull { it.isFile }
            val prefs = file?.let { JSONObject(it.readText()).optJSONObject("ui_prefs") }
            // palette_chosen is recorded since 1.1.0; absent with a palette
            // stored means it was chosen (ui-prefs.ts sanitizeUiPrefs)
            if (prefs == null || !prefs.optBoolean("palette_chosen", true)) null
            else {
                chosenPalette = prefs.optString("palette", "").ifEmpty { null }
                val known = PALETTE_BACKGROUNDS[prefs.optString("palette", "")]
                val own = prefs.optJSONObject("palette_overrides")?.optString("--bg-primary", "")
                    ?.takeIf { it.matches(Regex("#[0-9a-fA-F]{6}")) }
                when {
                    known == null -> null
                    own != null -> own to known.second
                    else -> known
                }
            }
        } catch (e: Exception) {
            null
        }
        return if (stored != null) Color.parseColor(stored.first) to stored.second else null to systemLight
    }

    // Whether volume key PTT is enabled. Kept in AUDIO_PREFS, as the speaker pick below;
    // the page reads it through getVolumeKeyPtt
    @Volatile private var volumeKeyPttEnabled = false
    private var volumeKeyPttActive = false
    // Whether a press is what talks, as the page's voice mode says (setPushToTalk)
    @Volatile private var pushToTalk = true

    /** As the camera was asked for: whether it had been refused once, and when (the answer says "never" by them). */
    private var cameraRationale = false
    private var cameraAskedAt = 0L
    private var webViewRef: WebView? = null
    private var audioManager: AudioManager? = null
    // The loudspeaker rather than the earpiece, the default for a VoIP app.
    // The user's own pick is kept in AUDIO_PREFS (the one place it lives; the
    // page reads it through getSpeakerphone). A headset, when one is there,
    // carries the call whatever this says.
    @Volatile private var speakerOn = true
    // The channel the voice service is up for; null while not in a call
    private var voiceChannel: String? = null
    // Whether the microphone was allowed when the call's service last started
    private var micAllowed = true
    // What the window opened in (launchLook), for the WebView to keep showing
    // until the page paints
    private var launchBackground: Int? = null
    private val mainHandler = Handler(Looper.getMainLooper())
    // Android 11 and older: a classic Bluetooth headset's voice link, started
    // by us (applyLegacyRoute) and stopped when the call ends
    private var scoStarted = false
    private var scoReceiverRegistered = false
    // The call's audio focus while in voice; null outside a call
    private var callFocus: AudioFocusRequest? = null
    // Looking for a phone call after another app took the focus (phoneCallCheck)
    private var watchingForCall = false
    // BLUETOOTH_CONNECT is asked for once per app run at most
    private var bluetoothAsked = false

    // Android 12+ drops MODE_IN_COMMUNICATION again while the app that set it
    // has no call audio running — between talkers, with push-to-talk up. Set it
    // again the moment ours starts, so the echo canceller has its mode.
    // Only from MODE_NORMAL: a phone call's own modes (ringing, in call) are
    // never fought over.
    private fun reassertCallMode() {
        val am = audioManager ?: return
        if (voiceChannel != null && am.mode == AudioManager.MODE_NORMAL) applyCallAudio()
    }
    private val playbackCallback = object : AudioManager.AudioPlaybackCallback() {
        override fun onPlaybackConfigChanged(configs: MutableList<AudioPlaybackConfiguration>) {
            reassertCallMode()
        }
    }
    private val recordingCallback = object : AudioManager.AudioRecordingCallback() {
        override fun onRecordingConfigChanged(configs: MutableList<AudioRecordingConfiguration>) {
            reassertCallMode()
        }
    }

    // A headset plugged in, unplugged, connected or gone: the call follows it.
    // Registering also reports every device already there, which re-picks the
    // same route and changes nothing.
    private val deviceCallback = object : AudioDeviceCallback() {
        override fun onAudioDevicesAdded(addedDevices: Array<out AudioDeviceInfo>?) {
            rerouteCall()
            // Earbuds switched on during the call: the permission they may need
            if (voiceChannel != null && wantsBluetoothPermission()) {
                bluetoothAsked = true
                ActivityCompat.requestPermissions(
                    this@MainActivity,
                    arrayOf(Manifest.permission.BLUETOOTH_CONNECT),
                    REQUEST_BLUETOOTH_CONNECT
                )
            }
        }
        override fun onAudioDevicesRemoved(removedDevices: Array<out AudioDeviceInfo>?) {
            rerouteCall()
        }
    }

    // Android 11 and older: the Bluetooth voice link came up, so it gets the
    // call (set again here: some versions want it after the link is up)
    private val scoReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            val state = intent?.getIntExtra(AudioManager.EXTRA_SCO_AUDIO_STATE, AudioManager.SCO_AUDIO_STATE_ERROR)
            if (state == AudioManager.SCO_AUDIO_STATE_CONNECTED && scoStarted) {
                @Suppress("DEPRECATION")
                audioManager?.isBluetoothScoOn = true
            }
        }
    }

    // The focus while in voice. Losing it is not muting: a navigation prompt,
    // a video or a ringtone all take it. Only a phone call that is answered or
    // dialled (MODE_IN_CALL) mutes, and only ever mutes: nothing here unmutes.
    private val focusListener = AudioManager.OnAudioFocusChangeListener { change ->
        when (change) {
            AudioManager.AUDIOFOCUS_LOSS, AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> startPhoneCallWatch()
            AudioManager.AUDIOFOCUS_GAIN -> stopPhoneCallWatch()
        }
    }

    // Telecom takes the focus as the phone rings, and only sets MODE_IN_CALL
    // once the call is answered (or right away when dialling out), so the mode
    // is looked at again each second until then. Ringing alone does not mute:
    // a declined call would leave the user muted for nothing.
    private val phoneCallCheck = object : Runnable {
        override fun run() {
            val am = audioManager
            if (!watchingForCall || am == null || voiceChannel == null) {
                watchingForCall = false
                return
            }
            if (am.mode == AudioManager.MODE_IN_CALL) {
                watchingForCall = false
                // Mute only (never a toggle, which could unmute)
                evaluateJs("window.__voipc_mute_for_call && window.__voipc_mute_for_call()")
                return
            }
            mainHandler.postDelayed(this, CALL_WATCH_MS)
        }
    }

    private fun startPhoneCallWatch() {
        if (watchingForCall || voiceChannel == null) return
        watchingForCall = true
        mainHandler.post(phoneCallCheck)
    }

    private fun stopPhoneCallWatch() {
        watchingForCall = false
        mainHandler.removeCallbacks(phoneCallCheck)
    }

    // A file the page asked to save (VoIPCBridge.saveFile): it waits in
    // `save-out` until the system's "save to" picker answers, is copied to
    // where the person chose, and goes. One at a time: a second ask while the
    // picker is open is refused, so no answer lands on the wrong file.
    @Volatile private var pendingSave: File? = null
    private var pendingSaveMime = "application/octet-stream"
    private val saveDocument = registerForActivityResult(
        object : ActivityResultContracts.CreateDocument("application/octet-stream") {
            override fun createIntent(context: Context, input: String): Intent =
                super.createIntent(context, input).setType(pendingSaveMime)
        }
    ) { uri -> finishSave(uri) }

    private fun finishSave(uri: Uri?) {
        val file = pendingSave ?: return
        if (uri == null) {
            // The person backed out of the picker
            file.delete()
            pendingSave = null
            evaluateJs("window.__voipc_saved && window.__voipc_saved(null)")
            return
        }
        // Off the UI thread: up to 64 MiB to a provider that may be slow
        Thread {
            val ok = runCatching {
                contentResolver.openOutputStream(uri)?.use { out -> file.inputStream().use { it.copyTo(out) } } != null
            }.getOrDefault(false)
            // A document left half written is no copy of the file
            if (!ok) runCatching { DocumentsContract.deleteDocument(contentResolver, uri) }
            file.delete()
            pendingSave = null
            evaluateJs("window.__voipc_saved && window.__voipc_saved($ok)")
        }.start()
    }

    // JS interface exposed as window.__VoIPC in the WebView
    inner class VoIPCBridge {
        /**
         * Save a file the page has put in `save-out` (files.rs `save_file`),
         * where the system's own picker lets the person choose. Only a path in
         * there is taken, so the page can copy nothing else of the app's out.
         * Never opened or run.
         */
        @JavascriptInterface
        fun saveFile(path: String, name: String, mime: String) {
            val file = File(path).canonicalFile
            val home = File(applicationInfo.dataDir).canonicalPath + File.separator
            val inSaveOut = file.parentFile?.name == "save-out" && file.path.startsWith(home) && file.isFile
            if (!inSaveOut || pendingSave != null) {
                if (inSaveOut) file.delete()
                evaluateJs("window.__voipc_saved && window.__voipc_saved(false)")
                return
            }
            this@MainActivity.runOnUiThread {
                pendingSave = file
                pendingSaveMime = mime.takeIf { Regex("""^[\w.+-]+/[\w.+-]+$""").matches(it) }
                    ?: "application/octet-stream"
                saveDocument.launch(name)
            }
        }

        @JavascriptInterface
        fun startVoiceService(channelName: String) {
            this@MainActivity.startVoiceService(channelName)
        }

        @JavascriptInterface
        fun stopVoiceService() {
            this@MainActivity.stopVoiceService()
        }

        /** The call's connection went and the page is getting it back: the service stays. */
        @JavascriptInterface
        fun voiceReconnecting() {
            this@MainActivity.voiceReconnecting()
        }

        @JavascriptInterface
        fun setVolumeKeyPtt(enabled: Boolean) {
            this@MainActivity.volumeKeyPttEnabled = enabled
            getSharedPreferences(AUDIO_PREFS, Context.MODE_PRIVATE).edit().putBoolean(PREF_VOLUME_KEY, enabled).apply()
        }

        /** The voice mode is push to talk: only then does the volume key talk. */
        @JavascriptInterface
        fun setPushToTalk(on: Boolean) {
            this@MainActivity.pushToTalk = on
        }

        /** The kept switch, for the page's settings at start. */
        @JavascriptInterface
        fun getVolumeKeyPtt(): Boolean = this@MainActivity.volumeKeyPttEnabled

        /**
         * Which way round the status- and navigation-bar icons should be
         * drawn, for the palette the user has chosen.
         *
         * The bars are transparent and the page paints its own background into
         * them, so the icons are the only part Android still owns — and white
         * icons on the Slate light palette are invisible.
         */
        @JavascriptInterface
        fun setSystemBarsLight(light: Boolean) {
            this@MainActivity.runOnUiThread {
                WindowInsetsControllerCompat(window, window.decorView).apply {
                    isAppearanceLightStatusBars = light
                    isAppearanceLightNavigationBars = light
                }
            }
        }

        /** The user's speaker (true) or earpiece pick, kept across starts. */
        @JavascriptInterface
        fun setSpeakerphone(enabled: Boolean) {
            this@MainActivity.runOnUiThread {
                this@MainActivity.rememberSpeaker(enabled)
                if (this@MainActivity.voiceChannel != null) this@MainActivity.applyCallAudio()
            }
        }

        /** The remembered pick, for the page's speaker button at start. */
        @JavascriptInterface
        fun getSpeakerphone(): Boolean = this@MainActivity.speakerOn

        /** A notification's built-in tone, its notes from the page (lib/sounds.ts). */
        @JavascriptInterface
        fun playTone(notes: String) {
            Tones.play(notes, audioManager?.mode == AudioManager.MODE_IN_COMMUNICATION)
        }

        /**
         * The camera, asked for on its first use (lib/android-camera.ts). The page hears "yes",
         * "no", or "never" once Android asks no more.
         */
        @JavascriptInterface
        fun askCamera() {
            this@MainActivity.runOnUiThread {
                val may = ContextCompat.checkSelfPermission(this@MainActivity, Manifest.permission.CAMERA)
                if (may == PackageManager.PERMISSION_GRANTED) {
                    this@MainActivity.answerCamera("yes")
                } else {
                    cameraRationale = shouldShowRequestPermissionRationale(Manifest.permission.CAMERA)
                    cameraAskedAt = SystemClock.elapsedRealtime()
                    ActivityCompat.requestPermissions(
                        this@MainActivity, arrayOf(Manifest.permission.CAMERA), REQUEST_CAMERA
                    )
                }
            }
        }

        /** VoIPC's own page in the phone's settings, for a permission Android asks for no more. */
        @JavascriptInterface
        fun openAppSettings() {
            this@MainActivity.runOnUiThread {
                val page = Uri.fromParts("package", packageName, null)
                runCatching { startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, page)) }
            }
        }

        /** Somebody's share or camera is on screen: the display stays on (stores/keep-awake.ts). */
        @JavascriptInterface
        fun setKeepScreenOn(on: Boolean) {
            this@MainActivity.runOnUiThread {
                if (on) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                else window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            }
        }
    }

    // Listen for actions from VoiceService notification
    private val actionReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            when (intent?.action) {
                VoiceService.ACTION_DISCONNECT -> {
                    evaluateJs("window.__voipc_disconnect && window.__voipc_disconnect()")
                }
                VoiceService.ACTION_MUTE -> {
                    evaluateJs("window.__voipc_toggle_mute && window.__voipc_toggle_mute()")
                }
                VoiceService.ACTION_DEAFEN -> {
                    evaluateJs("window.__voipc_toggle_deafen && window.__voipc_toggle_deafen()")
                }
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        // Transparent bars with no scrim and light icons, rather than the
        // `enableEdgeToEdge()` default, which is `SystemBarStyle.auto(...)`:
        // that reads the *system* day/night setting at onCreate and paints a
        // 90%-white scrim across the navigation bar of a dark app, with dark
        // status icons that vanish against it. The page paints its own
        // background into both strips and keeps its content out of them with
        // env(safe-area-inset-*), so there is nothing here for Android to
        // improve. `setSystemBarsLight` flips the icons when the palette
        // changes; this is the starting point, from the stored palette
        // (launchLook), so the icons already suit the first frame.
        val (launchColour, launchLight) = launchLook()
        val bars = if (launchLight) SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT)
            else SystemBarStyle.dark(Color.TRANSPARENT)
        enableEdgeToEdge(statusBarStyle = bars, navigationBarStyle = bars)
        launchColour?.let { window.setBackgroundDrawable(ColorDrawable(it)) }
        launchBackground = launchColour
        // Before the WebView exists, so the page's first read finds them
        val kept = getSharedPreferences(AUDIO_PREFS, Context.MODE_PRIVATE)
        speakerOn = kept.getBoolean(PREF_SPEAKER, true)
        volumeKeyPttEnabled = kept.getBoolean(PREF_VOLUME_KEY, false)
        super.onCreate(savedInstanceState)

        // The splash Android draws before any of this runs comes from the theme
        // alone: tell it the palette's for next time (Android 13+), or let it
        // follow the system's mode again when no palette was chosen
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            splashScreen.setSplashScreenTheme(chosenPalette?.let { LAUNCH_THEMES[it] } ?: Resources.ID_NULL)
        }

        audioManager = getSystemService(Context.AUDIO_SERVICE) as AudioManager
        audioManager?.registerAudioPlaybackCallback(playbackCallback, null)
        audioManager?.registerAudioRecordingCallback(recordingCallback, null)
        audioManager?.registerAudioDeviceCallback(deviceCallback, mainHandler)

        // The microphone is asked for on joining voice (startVoiceService),
        // not at every cold start: a "don't ask again" answered here, before
        // the page had loaded, reached no handler and was never shown (H4-18).

        // Request POST_NOTIFICATIONS permission (required on Android 13+ for foreground service notification)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS)
            != PackageManager.PERMISSION_GRANTED) {
            ActivityCompat.requestPermissions(
                this,
                arrayOf(Manifest.permission.POST_NOTIFICATIONS),
                REQUEST_POST_NOTIFICATIONS
            )
        }

        // Register broadcast receiver for notification actions
        val filter = IntentFilter().apply {
            addAction(VoiceService.ACTION_DISCONNECT)
            addAction(VoiceService.ACTION_MUTE)
            addAction(VoiceService.ACTION_DEAFEN)
        }
        // Not exported on every API level: below 33 a plain registerReceiver
        // lets any installed app send ACTION_MUTE, which toggles — unmutes.
        // ContextCompat guards the old levels with a signature permission.
        ContextCompat.registerReceiver(this, actionReceiver, filter, ContextCompat.RECEIVER_NOT_EXPORTED)

        // The on-screen keyboard. Edge to edge, the window no longer shrinks
        // for it (adjustResize is a no-op once the app draws behind the
        // system bars), and the page is exactly the window's height — so the
        // message box at the bottom sat under the keyboard. The content view
        // is padded by the keyboard's height instead, less the navigation
        // bar's, which the page already keeps clear itself with
        // env(safe-area-inset-bottom). The insets go on to the WebView
        // unchanged, so those env() values stay right.
        val content = findViewById<View>(android.R.id.content)
        ViewCompat.setOnApplyWindowInsetsListener(content) { view, insets ->
            val ime = insets.getInsets(WindowInsetsCompat.Type.ime()).bottom
            val nav = insets.getInsets(WindowInsetsCompat.Type.navigationBars()).bottom
            view.setPadding(0, 0, 0, if (ime > nav) ime - nav else 0)
            insets
        }

        // Back closes what is open on the page, topmost first — a menu, a
        // dialog, the stream or mixer view, a drawer (stores/back-stack.ts).
        // Only with nothing open does it leave, and then by putting the app
        // in the background rather than finishing it: finishing used to end
        // the call along with the activity. TauriActivity turns wry's own
        // handler off (handleBackNavigation = false), so this is the only one.
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                val webView = webViewRef ?: findWebView(window.decorView)
                if (webView == null) {
                    moveTaskToBack(true)
                    return
                }
                webView.evaluateJavascript(
                    "(window.__voipc_back ? window.__voipc_back() : false) === true",
                ) { handled ->
                    if (handled != "true") moveTaskToBack(true)
                }
            }
        })
    }

    // Called by wry as it creates the WebView, before the first page load: an
    // interface added after a load only shows up on the next one. It was a
    // 500 ms timer, which a slow cold start could beat, leaving the call with
    // no foreground service and no speaker control (H4-15).
    override fun onWebViewCreate(webView: WebView) {
        webViewRef = webView
        // A WebView paints its own default (white, or black in night mode)
        // until the page's first frame: the same colour as the window instead,
        // or the window's own showing through, so a cold start does not flash
        webView.setBackgroundColor(launchBackground ?: Color.TRANSPARENT)
        webView.addJavascriptInterface(VoIPCBridge(), "__VoIPC")
        // Security hardening: disable unnecessary WebView features
        webView.settings.setGeolocationEnabled(false)
        webView.settings.mediaPlaybackRequiresUserGesture = true
        webView.settings.javaScriptCanOpenWindowsAutomatically = false
    }

    /**
     * The call's audio routing, for as long as the call lasts. The platform's
     * echo cancellation only runs in MODE_IN_COMMUNICATION, so the loudspeaker
     * is chosen as the communication device rather than by dropping to
     * MODE_NORMAL, which played the speaker straight into the microphone (H3-01).
     */
    private fun applyCallAudio() {
        val am = audioManager ?: return
        am.mode = AudioManager.MODE_IN_COMMUNICATION
        applyRoute(am)
    }

    /**
     * Where the call is heard: a headset first (hearing aid, LE Audio or
     * classic Bluetooth, then wired or USB), else the speaker or the earpiece
     * as the user last chose. The page is told which, so the speaker button
     * does not claim a route the call is not on.
     */
    private fun applyRoute(am: AudioManager) {
        val route = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) applyCommunicationDevice(am)
            else applyLegacyRoute(am)
        evaluateJs("window.__voipc_audio_route && window.__voipc_audio_route('$route')")
    }

    private fun rerouteCall() {
        val am = audioManager ?: return
        if (voiceChannel != null) applyRoute(am)
    }

    /** Android 12+: the communication device, picked from what the system offers. */
    @RequiresApi(Build.VERSION_CODES.S)
    private fun applyCommunicationDevice(am: AudioManager): String {
        val devices = am.availableCommunicationDevices
        val headset = listOf(
            setOf(
                AudioDeviceInfo.TYPE_HEARING_AID,
                AudioDeviceInfo.TYPE_BLE_HEADSET,
                AudioDeviceInfo.TYPE_BLUETOOTH_SCO,
            ),
            setOf(
                AudioDeviceInfo.TYPE_WIRED_HEADSET,
                AudioDeviceInfo.TYPE_USB_HEADSET,
                AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
            ),
        ).firstNotNullOfOrNull { tier -> devices.firstOrNull { it.type in tier } }
        val builtInType = if (speakerOn) AudioDeviceInfo.TYPE_BUILTIN_SPEAKER
            else AudioDeviceInfo.TYPE_BUILTIN_EARPIECE
        val builtIn = devices.firstOrNull { it.type == builtInType }
        // The headset, or the built-in pick when the system refuses it; the
        // same device again is left alone, as setting it re-routes the streams
        val chosen = listOfNotNull(headset, builtIn).firstOrNull { device ->
            am.communicationDevice?.id == device.id ||
                runCatching { am.setCommunicationDevice(device) }.getOrDefault(false)
        }
        if (chosen == null) am.clearCommunicationDevice()
        return when (chosen?.type) {
            null -> builtInRoute()
            AudioDeviceInfo.TYPE_BUILTIN_SPEAKER -> "speaker"
            AudioDeviceInfo.TYPE_BUILTIN_EARPIECE -> "earpiece"
            else -> "headset"
        }
    }

    /**
     * Android 11 and older: a classic Bluetooth headset needs its voice link
     * started; a wired one (or a hearing aid) takes the call by itself once
     * the speakerphone is off.
     */
    @Suppress("DEPRECATION")
    private fun applyLegacyRoute(am: AudioManager): String {
        val outputs = am.getDevices(AudioManager.GET_DEVICES_OUTPUTS)
        val bluetooth = outputs.any { it.type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO } &&
            am.isBluetoothScoAvailableOffCall
        val wired = outputs.any {
            it.type == AudioDeviceInfo.TYPE_WIRED_HEADSET ||
                it.type == AudioDeviceInfo.TYPE_WIRED_HEADPHONES ||
                it.type == AudioDeviceInfo.TYPE_USB_HEADSET ||
                it.type == AudioDeviceInfo.TYPE_HEARING_AID
        }
        // Each set only when it changes something: a set re-routes the streams
        if (bluetooth) {
            if (am.isSpeakerphoneOn) am.isSpeakerphoneOn = false
            if (!scoStarted) {
                scoStarted = true
                if (!scoReceiverRegistered) {
                    ContextCompat.registerReceiver(
                        this, scoReceiver, IntentFilter(AudioManager.ACTION_SCO_AUDIO_STATE_UPDATED),
                        ContextCompat.RECEIVER_EXPORTED
                    )
                    scoReceiverRegistered = true
                }
                runCatching { am.startBluetoothSco() }
            }
            if (!am.isBluetoothScoOn) am.isBluetoothScoOn = true
            return "headset"
        }
        stopSco(am)
        val speaker = !wired && speakerOn
        if (am.isSpeakerphoneOn != speaker) am.isSpeakerphoneOn = speaker
        return if (wired) "headset" else builtInRoute()
    }

    @Suppress("DEPRECATION")
    private fun stopSco(am: AudioManager) {
        if (scoStarted) {
            scoStarted = false
            am.isBluetoothScoOn = false
            runCatching { am.stopBluetoothSco() }
        }
        if (scoReceiverRegistered) {
            scoReceiverRegistered = false
            runCatching { unregisterReceiver(scoReceiver) }
        }
    }

    private fun builtInRoute(): String = if (speakerOn) "speaker" else "earpiece"

    /** The user's speaker/earpiece pick, kept for the next start. */
    private fun rememberSpeaker(on: Boolean) {
        speakerOn = on
        getSharedPreferences(AUDIO_PREFS, Context.MODE_PRIVATE).edit().putBoolean(PREF_SPEAKER, on).apply()
    }

    /**
     * Audio focus for the call, so other apps' music and videos get quieter
     * (ducked) rather than paused, and a phone call is noticed (focusListener).
     * Refused focus (a phone call already on) starts the same watch.
     */
    private fun requestCallFocus(am: AudioManager) {
        val request = callFocus ?: AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK)
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                    .build()
            )
            .setOnAudioFocusChangeListener(focusListener, mainHandler)
            .build()
        callFocus = request
        if (am.requestAudioFocus(request) != AudioManager.AUDIOFOCUS_REQUEST_GRANTED) startPhoneCallWatch()
    }

    private fun releaseCallAudio() {
        val am = audioManager ?: return
        stopPhoneCallWatch()
        callFocus?.let { am.abandonAudioFocusRequest(it) }
        callFocus = null
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            am.clearCommunicationDevice()
        } else {
            stopSco(am)
            @Suppress("DEPRECATION")
            am.isSpeakerphoneOn = false
        }
        am.mode = AudioManager.MODE_NORMAL
        // No headset has a call now; the button shows the user's own pick
        evaluateJs("window.__voipc_audio_route && window.__voipc_audio_route('${builtInRoute()}')")
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        val granted = grantResults.isNotEmpty() && grantResults[0] == PackageManager.PERMISSION_GRANTED
        // Bluetooth may come with the microphone (startVoiceService asks for
        // both at once) or alone: with it, a Bluetooth headset can take the call
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            val bt = permissions.indexOf(Manifest.permission.BLUETOOTH_CONNECT)
            if (bt >= 0 && bt < grantResults.size && grantResults[bt] == PackageManager.PERMISSION_GRANTED) {
                rerouteCall()
            }
        }
        when (requestCode) {
            REQUEST_RECORD_AUDIO -> {
                if (granted) {
                    android.util.Log.i("VoIPC", "RECORD_AUDIO permission granted")
                    // Started before the answer, the service holds no
                    // microphone type yet, and the capture the join opened
                    // failed: restart both now.
                    voiceChannel?.let { startVoiceService(it) }
                    evaluateJs("window.__voipc_mic_granted && window.__voipc_mic_granted()")
                } else {
                    android.util.Log.w("VoIPC", "RECORD_AUDIO permission denied — microphone will not work")
                    evaluateJs("window.__voipc_permission_denied && window.__voipc_permission_denied('RECORD_AUDIO')")
                }
            }
            REQUEST_POST_NOTIFICATIONS -> {
                if (granted) {
                    android.util.Log.i("VoIPC", "POST_NOTIFICATIONS permission granted")
                } else {
                    android.util.Log.w("VoIPC", "POST_NOTIFICATIONS permission denied — call notification won't show")
                    evaluateJs("window.__voipc_permission_denied && window.__voipc_permission_denied('POST_NOTIFICATIONS')")
                }
            }
            REQUEST_CAMERA -> answerCamera(
                when {
                    granted -> "yes"
                    // Refused at once: Android showed no question and shows none any more. One
                    // closed with Back counts for nothing there, and is asked again
                    grantResults.isNotEmpty() && !cameraRationale &&
                        !shouldShowRequestPermissionRationale(Manifest.permission.CAMERA) &&
                        SystemClock.elapsedRealtime() - cameraAskedAt < 500 -> "never"
                    else -> "no"
                }
            )
        }
    }

    private fun answerCamera(answer: String) {
        evaluateJs("window.__voipc_camera_answer && window.__voipc_camera_answer('$answer')")
    }

    override fun onDestroy() {
        // Destroyed in a call (Android made the activity anew): the next one knows of no call, and
        // the phone would stay in call mode, other apps' sound held back, until the app is gone
        if (voiceChannel != null) releaseCallAudio()
        audioManager?.unregisterAudioPlaybackCallback(playbackCallback)
        audioManager?.unregisterAudioRecordingCallback(recordingCallback)
        audioManager?.unregisterAudioDeviceCallback(deviceCallback)
        stopPhoneCallWatch()
        mainHandler.removeCallbacks(pageAwake)
        if (scoReceiverRegistered) {
            scoReceiverRegistered = false
            runCatching { unregisterReceiver(scoReceiver) }
        }
        unregisterReceiver(actionReceiver)
        super.onDestroy()
    }

    /** Volume down is the talk key now; anywhere else it is the volume. */
    private fun volumeKeyTalks(): Boolean = volumeKeyPttEnabled && pushToTalk && voiceChannel != null

    override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
        // A press that began as talking stays one until its release, whatever ended meanwhile
        if (keyCode == KeyEvent.KEYCODE_VOLUME_DOWN && (volumeKeyPttActive || volumeKeyTalks())) {
            if (!volumeKeyPttActive) {
                volumeKeyPttActive = true
                evaluateJs("window.__voipc_ptt_press && window.__voipc_ptt_press()")
            }
            return true // Consume the event
        }
        return super.onKeyDown(keyCode, event)
    }

    override fun onKeyUp(keyCode: Int, event: KeyEvent?): Boolean {
        if (keyCode == KeyEvent.KEYCODE_VOLUME_DOWN && volumeKeyPttActive) {
            volumeKeyPttActive = false
            evaluateJs("window.__voipc_ptt_release && window.__voipc_ptt_release()")
            return true
        }
        return super.onKeyUp(keyCode, event)
    }

    private fun evaluateJs(js: String) {
        runOnUiThread {
            (webViewRef ?: findWebView(window.decorView))?.evaluateJavascript(js, null)
        }
    }

    private fun findWebView(view: View): WebView? {
        if (view is WebView) return view
        if (view is ViewGroup) {
            for (i in 0 until view.childCount) {
                val result = findWebView(view.getChildAt(i))
                if (result != null) return result
            }
        }
        return null
    }

    // Start the foreground voice service, and ask for the microphone the
    // first time a call needs it
    fun startVoiceService(channelName: String) {
        runOnUiThread {
            letPageSleep()
            voiceChannel = channelName
            applyCallAudio()
            audioManager?.let { requestCallFocus(it) }
            val intent = Intent(this, VoiceService::class.java).apply {
                putExtra(VoiceService.EXTRA_CHANNEL_NAME, channelName)
            }
            VoiceService.refused = false
            // From the background Android refuses with an exception (12+), which would end
            // the app: onResume asks again
            runCatching { startForegroundService(intent) }.onFailure {
                android.util.Log.w("VoIPC", "the call's service was refused", it)
                VoiceService.refused = true
            }
            // The microphone first: onRequestPermissionsResult reads its answer
            // at index 0. Bluetooth rides along only when a Bluetooth device is
            // there, once per app run; the call never waits for either answer.
            val wanted = mutableListOf<String>()
            micAllowed = mayRecord()
            if (!micAllowed) wanted.add(Manifest.permission.RECORD_AUDIO)
            if (wantsBluetoothPermission()) {
                bluetoothAsked = true
                wanted.add(Manifest.permission.BLUETOOTH_CONNECT)
            }
            if (wanted.isNotEmpty()) {
                val code = if (wanted[0] == Manifest.permission.RECORD_AUDIO) REQUEST_RECORD_AUDIO
                    else REQUEST_BLUETOOTH_CONNECT
                ActivityCompat.requestPermissions(this, wanted.toTypedArray(), code)
            }
        }
    }

    private fun mayRecord(): Boolean =
        ContextCompat.checkSelfPermission(this, Manifest.permission.RECORD_AUDIO) ==
            PackageManager.PERMISSION_GRANTED

    /**
     * Android 12+ guards Bluetooth devices with BLUETOOTH_CONNECT; without it
     * a Bluetooth headset may not be offered for the call. Asked for when one
     * is connected (the output list names it without the permission), not on
     * every phone, and once per app run.
     */
    private fun wantsBluetoothPermission(): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S || bluetoothAsked) return false
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.BLUETOOTH_CONNECT)
            == PackageManager.PERMISSION_GRANTED) return false
        val am = audioManager ?: return false
        return am.getDevices(AudioManager.GET_DEVICES_OUTPUTS).any {
            it.type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO ||
                it.type == AudioDeviceInfo.TYPE_BLUETOOTH_A2DP ||
                it.type == AudioDeviceInfo.TYPE_BLE_HEADSET ||
                it.type == AudioDeviceInfo.TYPE_HEARING_AID
        }
    }

    // Five minutes after it was last seen, a WebView stops its page's timers for good: with the
    // phone in a pocket the page heard that the connection went and never tried again. While
    // the call is being got back the page counts as shown, whatever the screen does; said again,
    // since Android says otherwise when the app leaves the screen meanwhile
    private var pageHeld = false
    private val pageAwake = object : Runnable {
        override fun run() {
            webViewRef?.let {
                it.onResume()
                it.dispatchWindowVisibilityChanged(View.VISIBLE)
            }
            mainHandler.postDelayed(this, 20_000)
        }
    }

    /** The call is back or given up: the page is as shown as its window again. */
    private fun letPageSleep() {
        if (!pageHeld) return
        pageHeld = false
        mainHandler.removeCallbacks(pageAwake)
        if (lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) return
        webViewRef?.let {
            it.dispatchWindowVisibilityChanged(View.GONE)
            it.onPause()
        }
    }

    // The service stays up and says so: stopped here, Android would refuse to start it
    // again once the call is back, with the app in the background
    fun voiceReconnecting() {
        runOnUiThread {
            val channel = voiceChannel ?: return@runOnUiThread
            if (!pageHeld) {
                pageHeld = true
                // Not at once, since the page then tries at once: a relay that restarts still
                // answers for half a second, and that connection would die without a word
                mainHandler.postDelayed(pageAwake, 3_000)
            }
            val intent = Intent(this, VoiceService::class.java).apply {
                action = VoiceService.ACTION_RECONNECTING
                putExtra(VoiceService.EXTRA_CHANNEL_NAME, channel)
            }
            runCatching { startService(intent) }.onFailure {
                android.util.Log.w("VoIPC", "the call's notification stays as it was", it)
            }
        }
    }

    override fun onResume() {
        super.onResume()
        val channel = voiceChannel ?: return
        // Allowed in the system's settings meanwhile, which tells no app
        val granted = !micAllowed && mayRecord()
        // Refused in the background, or up without its microphone type
        if (VoiceService.refused || granted) startVoiceService(channel)
        if (granted) evaluateJs("window.__voipc_mic_granted && window.__voipc_mic_granted()")
    }

    // Stop the foreground voice service
    fun stopVoiceService() {
        runOnUiThread {
            letPageSleep()
            if (voiceChannel != null) releaseCallAudio()
            voiceChannel = null
            VoiceService.refused = false
            stopService(Intent(this, VoiceService::class.java))
        }
    }
}
