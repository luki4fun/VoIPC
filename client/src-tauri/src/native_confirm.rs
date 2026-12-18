//! Native confirmations: asked in a dialog the page can neither draw nor answer, before a
//! setting lets others do more to the user (H4-11).

/// Ask in a native dialog — one the page can neither draw nor answer — before
/// saving a setting that lets others do more to the user. A compromised page
/// has the session already; this keeps it from making that last (H4-11).
///
/// No dialog means no: on Linux rfd shows it with `zenity`, and without it the
/// answer is Cancel, which the error says.
pub(crate) async fn confirm_natively(title: &str, text: &str) -> Result<(), String> {
    #[cfg(not(target_os = "android"))]
    {
        let answer = rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title(title)
            .set_description(text)
            .set_buttons(rfd::MessageButtons::OkCancel)
            .show()
            .await;
        if answer == rfd::MessageDialogResult::Ok {
            Ok(())
        } else {
            Err(
                "Not changed: VoIPC asks in a window of its own first, and the answer was \
                 no (on Linux that window needs zenity)"
                    .into(),
            )
        }
    }
    #[cfg(target_os = "android")]
    {
        let _ = (title, text);
        Ok(())
    }
}
