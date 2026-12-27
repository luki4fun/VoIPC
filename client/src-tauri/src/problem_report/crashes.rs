//! The last week's crashes of VoIPC and its WebView, from Windows' Application event log, each
//! as one line: when, which program and version, the faulting module, the exception and the
//! offset.
//!
//! Read with `wevtutil` (no admin needed, no window), as XML rather than text: the text form's
//! labels are in the system's language, the XML's names are not.

#[cfg(test)]
mod tests;

/// The programs whose crashes a report carries.
pub(crate) const APPS: &[&str] = &["voipc-client.exe", "msedgewebview2.exe"];
/// Crash lines a report carries at most, newest first.
pub(crate) const KEEP: usize = 20;
/// An event that does not parse is kept as it came, cut here.
pub(crate) const RAW_CAP: usize = 2000;

/// Application Error (1000) and Windows Error Reporting (1001) events of the last 7 days.
pub(crate) const QUERY: &str =
    "*[System[Provider[@Name='Application Error' or @Name='Windows Error \
     Reporting'] and (EventID=1000 or EventID=1001) and TimeCreated[timediff(@SystemTime) <= \
     604800000]]]";
/// Events asked for: every program's crashes come, and ours are picked out of them.
pub(crate) const ASK: u32 = 200;

/// This machine's recent crashes of [`APPS`], newest first, or the one line that says why
/// there are none to read.
#[cfg(target_os = "windows")]
pub(crate) async fn recent() -> Vec<String> {
    use std::process::Stdio;
    /// No console window flashes up for it
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = tokio::process::Command::new("wevtutil");
    cmd.args([
        "qe".to_string(),
        "Application".to_string(),
        format!("/q:{QUERY}"),
        format!("/c:{ASK}"),
        "/rd:true".to_string(),
        "/f:xml".to_string(),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .creation_flags(CREATE_NO_WINDOW)
    .kill_on_drop(true);
    let out = match tokio::time::timeout(std::time::Duration::from_secs(10), cmd.output()).await {
        Err(_) => return vec!["The event log did not answer within 10 s.".into()],
        Ok(Err(e)) => return vec![format!("The event log could not be read: {e}")],
        Ok(Ok(out)) => out,
    };
    if !out.status.success() {
        let why = decode(&out.stderr);
        return vec![format!(
            "The event log could not be read: {}",
            cap(why.trim(), 300)
        )];
    }
    let lines = parse(&decode(&out.stdout));
    if lines.is_empty() {
        vec!["No crash of VoIPC or its WebView in the last 7 days.".into()]
    } else {
        lines
    }
}

/// The app's own crash among `lines` ([`recent`]'s) that fell between two log lines, each of
/// which starts with its time: the first of the run before and the first of this one.
pub(crate) fn between(lines: &[String], from: &str, to: &str) -> Option<String> {
    let second = |line: &str| line.get(..19).map(str::to_owned);
    let (from, to) = (second(from)?, second(to)?);
    lines
        .iter()
        .find(|l| {
            l.contains("Z voipc-client.exe ") && second(l).is_some_and(|at| from <= at && at <= to)
        })
        .cloned()
}

/// `wevtutil`'s output: UTF-16 where it writes that (a byte-order mark, or NULs between ASCII
/// letters), else UTF-8.
pub(crate) fn decode(bytes: &[u8]) -> String {
    let utf16 = bytes.starts_with(&[0xff, 0xfe])
        || (bytes.len() >= 4 && bytes[1] == 0 && bytes[3] == 0 && bytes[0] != 0);
    if utf16 {
        let body = bytes.strip_prefix(&[0xff, 0xfe]).unwrap_or(bytes);
        let units: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// The events of `xml` (one `<Event>` after another) that name one of [`APPS`], each as one
/// line, at most [`KEEP`], in the order given.
pub(crate) fn parse(xml: &str) -> Vec<String> {
    events(xml)
        .filter(|e| names_ours(e))
        .map(|e| line(e).unwrap_or_else(|| raw(e)))
        .take(KEEP)
        .collect()
}

/// Each `<Event …>…</Event>` of the output.
fn events(xml: &str) -> impl Iterator<Item = &str> {
    let mut rest = xml;
    std::iter::from_fn(move || {
        let start = rest.find("<Event")?;
        let after = &rest[start..];
        let end = after.find("</Event>").map(|e| e + "</Event>".len());
        let Some(end) = end else {
            // A cut-off last event: as it is
            rest = "";
            return Some(after);
        };
        rest = &after[end..];
        Some(&after[..end])
    })
}

fn names_ours(event: &str) -> bool {
    let lower = event.to_ascii_lowercase();
    APPS.iter().any(|app| lower.contains(app))
}

/// An event's `<Data>` values, with their names where the system gives them (Windows 11 does,
/// older ones list them by position).
fn data(event: &str) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    let mut rest = event;
    while let Some(start) = rest.find("<Data") {
        let tag_rest = &rest[start + "<Data".len()..];
        // `<DataItem>` or anything else that only starts the same
        if !tag_rest.starts_with([' ', '>', '/']) {
            rest = tag_rest;
            continue;
        }
        let Some(close) = tag_rest.find('>') else {
            break;
        };
        let tag = &tag_rest[..close];
        let name = attr(tag, "Name");
        if tag.ends_with('/') {
            out.push((name, String::new()));
            rest = &tag_rest[close + 1..];
            continue;
        }
        let body = &tag_rest[close + 1..];
        let Some(end) = body.find("</Data>") else {
            break;
        };
        out.push((name, unescape(&body[..end])));
        rest = &body[end + "</Data>".len()..];
    }
    out
}

/// The value of `name='…'` (or `"…"`) in a tag's text.
fn attr(tag: &str, name: &str) -> Option<String> {
    let at = tag.find(&format!("{name}="))? + name.len() + 1;
    let quote = tag[at..].chars().next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let value = &tag[at + 1..];
    let end = value.find(quote)?;
    Some(unescape(&value[..end]))
}

/// The text of `<tag …>text</tag>`.
fn element(event: &str, tag: &str) -> Option<String> {
    let start = event.find(&format!("<{tag}"))?;
    let after = &event[start..];
    let open_end = after.find('>')? + 1;
    let body = &after[open_end..];
    let end = body.find(&format!("</{tag}>"))?;
    Some(unescape(body[..end].trim()))
}

/// The attribute `name` of the first `<tag …>`.
fn tag_attr(event: &str, tag: &str, name: &str) -> Option<String> {
    let start = event.find(&format!("<{tag} "))?;
    let after = &event[start..];
    let end = after.find('>')?;
    attr(&after[..end], name)
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// One event as one line, or none where it is not one of the two kinds or lacks its fields.
fn line(event: &str) -> Option<String> {
    let provider = tag_attr(event, "Provider", "Name")?;
    let id: u32 = element(event, "EventID")?.parse().ok()?;
    let time = tag_attr(event, "TimeCreated", "SystemTime")?;
    let time = format!("{}Z", time.get(..19)?);
    let data = data(event);
    // By name where there are names, else by the position the event's schema gives it
    let field = |name: &str, at: usize| -> Option<&str> {
        data.iter()
            .find(|(n, _)| n.as_deref() == Some(name))
            .or_else(|| data.get(at).filter(|(n, _)| n.is_none()))
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    };
    let or_unknown = |v: Option<&str>| v.unwrap_or("?").to_string();
    match (provider.as_str(), id) {
        ("Application Error", 1000) => Some(format!(
            "{time} {} version {} crashed in {} {}, exception 0x{}, offset 0x{}",
            field("AppName", 0)?,
            or_unknown(field("AppVersion", 1)),
            or_unknown(field("ModuleName", 3)),
            or_unknown(field("ModuleVersion", 4)),
            or_unknown(field("ExceptionCode", 6)).trim_start_matches("0x"),
            or_unknown(field("FaultingOffset", 7)).trim_start_matches("0x"),
        )),
        ("Windows Error Reporting", 1001) => {
            let kind = field("EventName", 2)?;
            let p = |i: usize| or_unknown(field(&format!("P{i}"), 4 + i));
            if kind == "APPCRASH" {
                Some(format!(
                    "{time} Windows Error Reporting APPCRASH: {} version {} crashed in {} {}, \
                     exception 0x{}, offset 0x{}",
                    p(1),
                    p(2),
                    p(4),
                    p(5),
                    p(7).trim_start_matches("0x"),
                    p(8).trim_start_matches("0x"),
                ))
            } else {
                // A hang (AppHangB1), a buffer overrun (BEX64): their signatures differ
                Some(format!(
                    "{time} Windows Error Reporting {kind}: {} version {}, signature {} {} {} {} {}",
                    p(1),
                    p(2),
                    p(4),
                    p(5),
                    p(6),
                    p(7),
                    p(8),
                ))
            }
        }
        _ => None,
    }
}

/// An event that would not parse: as it came, less the computer's name and the user's id,
/// cut at [`RAW_CAP`].
fn raw(event: &str) -> String {
    let mut text = event.replace(['\r', '\n'], " ");
    for (open, close) in [("<Computer>", "</Computer>"), ("<Security", ">")] {
        if let Some(start) = text.find(open) {
            if let Some(len) = text[start..].find(close) {
                text.replace_range(start..start + len + close.len(), "");
            }
        }
    }
    format!("unread event: {}", cap(&text, RAW_CAP))
}

fn cap(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((at, _)) => format!("{} [cut]", &s[..at]),
        None => s.to_string(),
    }
}
