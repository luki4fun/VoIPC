//! "Tell the developer": the report the person pressed Send on, sealed and posted to the
//! developer's inbox (`voipc_crypto::feedback::INBOX`), once, over TLS with a public certificate.
//! No other address, no retry by itself, and nothing kept here.

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use voipc_crypto::feedback::{self, Inbox, Sealed, INBOX, PATH};

use crate::http1::Http;

#[cfg(test)]
mod tests;

const NO_INBOX: &str = "This build of VoIPC sends no reports. Save it instead.";
const NO_ANSWER: &str = "The developer's inbox does not answer. Check your internet connection.";
/// How long the inbox has for all of it, the connecting apart.
const TIME: Duration = Duration::from_secs(30);

/// Where reports go and who reads them, for the dialog; `None` when this build sends none.
#[tauri::command]
pub fn problem_report_inbox() -> Option<Inbox> {
    INBOX
}

/// Sends `text`, as the dialog shows it, and answers with its reference.
#[tauri::command]
pub async fn problem_report_send(text: String) -> Result<String, String> {
    let inbox = INBOX.ok_or(NO_INBOX)?;
    let sealed = feedback::seal(inbox.key, &text).map_err(|e| e.to_string())?;
    let sent = async {
        let stream = crate::transport::connect_files(inbox.host, 443, false)
            .await
            .map_err(|e| {
                tracing::warn!("the developer's inbox: {e}");
                NO_ANSWER
            })?;
        tokio::time::timeout(TIME, post(stream, inbox.host, &sealed))
            .await
            .unwrap_or_else(|_| Err(NO_ANSWER.into()))
    };
    // Boxed: Android starts a command's future on a small stack (files.rs `cancellable`)
    Box::pin(sent).await?;
    // A later report carries this line, so the two are known to be one person's
    tracing::info!("problem report {} sent", sealed.reference);
    Ok(sealed.reference)
}

/// Posts the report on `stream`. The inbox answers with the reference it worked out itself:
/// the same one means that it has the whole report.
async fn post<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    host: &str,
    sealed: &Sealed,
) -> Result<(), String> {
    let head = format!(
        "POST {PATH} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/octet-stream\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        sealed.bytes.len()
    );
    let reply = Http::new(stream)
        .request(&head, &sealed.bytes)
        .await
        .map_err(|e| {
            tracing::warn!("the developer's inbox: {e}");
            NO_ANSWER
        })?;
    match reply.status {
        200 if reply.body == sealed.reference.as_bytes() => Ok(()),
        429 => Err("The developer's inbox takes no more reports right now. Try again in an hour, or save it.".into()),
        status => {
            tracing::warn!("the developer's inbox answered {status}");
            Err("The developer's inbox did not take the report. Try again later, or save it.".into())
        }
    }
}
