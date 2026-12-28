use super::*;
use crate::model::parse;
use std::time::{Duration, Instant};

const DAN: u64 = 1001;
const ZED: u64 = 1099;
const LEFT: u64 = 1050;
const OPEN: u64 = 210;
const PRIVATE: u64 = 212;

fn names() -> Names {
    let mut n = Names {
        members: HashMap::from([(DAN, "Dan D".to_string()), (LEFT, "Left Out".to_string())]),
        erased: HashSet::from([LEFT]),
        channels: HashMap::from([(OPEN, "general".to_string())]),
        emotes: HashMap::from([(7, "pog_2".to_string())]),
        anonymise: true,
        ..Names::default()
    };
    n.add_role(50, "Moderators");
    n
}

fn zed() -> User {
    User {
        id: ZED,
        username: "zed".into(),
        global_name: Some("Zed Z".into()),
        bot: false,
    }
}

fn all_on() -> ImportOptions {
    ImportOptions {
        channels: true,
        roles: true,
        permissions: true,
        members: true,
        bans: true,
        emotes: true,
        messages: true,
        threads: true,
        pins: true,
        reactions: true,
        anonymise: true,
        acknowledged: true,
    }
}

fn message(json: &str) -> Message {
    parse(json.as_bytes()).unwrap()
}

#[test]
fn the_table() {
    let n = names();
    let table: &[(&str, &str)] = &[
        ("plain words", "plain words"),
        ("", ""),
        ("<@1001>", "@Dan D"),
        ("<@!1001>", "@Dan D"),
        ("hi <@1001>, hi", "hi @Dan D, hi"),
        ("<@424242>", "@unknown"),
        ("<@&50>", "@&Moderators"),
        ("<@&51>", "@&unknown"),
        ("<#210>", "#general"),
        ("<#999>", "#unknown"),
        ("<:pog:7>", ":pog_2:"),
        ("<a:pog:7>", ":pog_2:"),
        ("<:other_one:8>", ":other_one:"),
        ("<a:other:8>", ":other:"),
        ("<t:1618953630>", "2021-04-20T21:20:30Z"),
        ("<t:1618953630:R>", "2021-04-20T21:20:30Z"),
        // Past what a date can say: left as it is
        ("<t:99999999999999>", "<t:99999999999999>"),
        ("<t:1618953630:Rx>", "<t:1618953630:Rx>"),
        // Not tokens at all
        ("<https://example.net>", "<https://example.net>"),
        ("</command:123>", "</command:123>"),
        ("<id:customize>", "<id:customize>"),
        ("a < b > c", "a < b > c"),
        ("<@>", "<@>"),
        ("<@&>", "<@&>"),
        ("<#>", "<#>"),
        ("<@1001", "<@1001"),
        ("<:pog:>", "<:pog:>"),
        ("<:pog:7", "<:pog:7"),
        ("<::7>", "<::7>"),
        // An id too long for a u64 is no id
        ("<@99999999999999999999999>", "<@99999999999999999999999>"),
        // Words beside multi-byte letters keep both
        ("\u{e9}<@1001>\u{e9}", "\u{e9}@Dan D\u{e9}"),
        ("<\u{e9}>", "<\u{e9}>"),
        // Pings stay plain words: the pane never honours them
        ("@everyone", "@everyone"),
        // Two in a row, and a false start before a real one
        ("<@1001><@1001>", "@Dan D@Dan D"),
        ("<<@1001>", "<@Dan D"),
    ];
    for (input, want) in table {
        assert_eq!(rewrite(input, &n, &[]), *want, "{input}");
    }
}

#[test]
fn hostile_input_stays_linear() {
    let n = names();
    let big = 1024 * 1024;
    let hostile = [
        "<".repeat(big),
        "<@".repeat(big / 2),
        "<@&".repeat(big / 3),
        "<t:".repeat(big / 3),
        "<a:".repeat(big / 3),
        "<:x".repeat(big / 3),
        "<@1".repeat(big / 3),
        "`".repeat(big),
        "``a".repeat(big / 3),
        "`a\n".repeat(big / 3),
        "~".repeat(big),
        "``` ".repeat(big / 4),
        "~~~ ".repeat(big / 4),
        format!("{}{}", "<".repeat(big / 2), "`".repeat(big / 2)),
    ];
    let started = Instant::now();
    for input in &hostile {
        rewrite(input, &n, &[]);
    }
    // Quadratic on a megabyte is hours. This is far over what linear takes, on any machine
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
    // What is no token comes out as it went in
    let s = "<".repeat(16 * 1024);
    assert_eq!(rewrite(&s, &n, &[]), s);
    let s = "<@".repeat(8 * 1024);
    assert_eq!(rewrite(&s, &n, &[]), s);
}

#[test]
fn an_ex_members_mention_does_not_name_them() {
    let n = names();
    // Discord's own message says who it was: with anonymise on, that is not used
    let said = rewrite("<@1099>", &n, &[zed()]);
    assert_eq!(said, "@Former member");
    assert!(!said.contains("Zed"));
    // The control: a member's does name them
    assert_eq!(rewrite("<@1001>", &n, &[zed()]), "@Dan D");
    // ... and so does an ex-member's, with anonymise off, from the message's own list
    let off = Names {
        anonymise: false,
        ..names()
    };
    assert_eq!(rewrite("<@1099>", &off, &[zed()]), "@Zed Z");
    // A bot that left is not a person to protect
    let bot = User { bot: true, ..zed() };
    assert_eq!(rewrite("<@1099>", &n, &[bot]), "@Zed Z");
}

#[test]
fn someone_left_out_is_never_named() {
    let n = names();
    // Read this run, on the list, and left out: an erased one and a held one
    assert_eq!(rewrite("<@1050>", &n, &[]), "@unknown");
    let held = Names {
        erased: HashSet::new(),
        held: HashSet::from([LEFT]),
        ..names()
    };
    assert_eq!(rewrite("<@1050>", &held, &[]), "@unknown");
    // The control: without the exclusion, the same id is named
    let in_again = Names {
        erased: HashSet::new(),
        ..names()
    };
    assert_eq!(rewrite("<@1050>", &in_again, &[]), "@Left Out");
}

#[test]
fn a_private_channels_name_does_not_leak() {
    let n = names();
    assert_eq!(rewrite("see <#212> now", &n, &[]), "see #unknown now");
    // The control: a public one is named
    assert_eq!(rewrite("see <#210> now", &n, &[]), "see #general now");
    // Whoever fills the map keeps it to that (plan.rs: `open_names`); the pane has
    // nothing more to go on
    assert!(!n.channels.contains_key(&PRIVATE));
}

#[test]
fn code_is_left_alone() {
    let n = names();
    for code in [
        "`<@1001>`",
        "``<@1001>``",
        "``` <@1001>\n<#210> ```",
        "~~~\n<@1001>\n~~~",
        // Never closed: to the end, as `CODE` reads it
        "```\n<@1001>",
        "~~~<@1001>",
    ] {
        assert_eq!(rewrite(code, &n, &[]), code);
    }
    // The control: outside it, in the same text, it is rewritten
    assert_eq!(
        rewrite("<@1001> `<@1001>` <@1001>", &n, &[]),
        "@Dan D `<@1001>` @Dan D"
    );
    assert_eq!(
        rewrite("```x``` <#210> ~~~y~~~ <#210>", &n, &[]),
        "```x``` #general ~~~y~~~ #general"
    );
    // A backtick with no partner on its line is no code
    assert_eq!(
        rewrite("` <@1001>\n` <@1001>", &n, &[]),
        "` @Dan D\n` @Dan D"
    );
    // One tilde is no fence
    assert_eq!(
        rewrite("~ <@1001> ~~ <@1001>", &n, &[]),
        "~ @Dan D ~~ @Dan D"
    );
}

#[test]
fn a_file_name_makes_no_link_and_no_definition() {
    let n = names();
    for evil in [
        r#"x](http://evil"#,
        r#"x]: http://evil"#,
        "x\n[y]: http://evil",
        r#"[a](b)<c>\`d"#,
    ] {
        let m = message(&format!(
            r#"{{"id":"1","author":{{"id":"1001"}},"attachments":[{{"id":"2","filename":{}}}]}}"#,
            serde_json::to_string(evil).unwrap()
        ));
        let row = row_of(&m, &n, &all_on()).unwrap();
        let line = row.body.strip_prefix("[attachment: ").unwrap();
        let name = line.strip_suffix(']').unwrap();
        // A `\` only of our own, before what would make an address a link (W1-37)
        let unescaped = name
            .replace("\\:", ":")
            .replace("\\.", ".")
            .replace("\\@", "@");
        for c in ['[', ']', '(', ')', '<', '>', '\\', '`', '\n'] {
            assert!(!unescaped.contains(c), "{c} in {name}");
        }
        assert_eq!(row.body.lines().count(), 1, "{}", row.body);
        assert_eq!(row.attachments[0].name, unescaped);
    }
    // An address in such a line is no link either (W1-37), and the file's own name, which
    // no Markdown draws, keeps what it said
    for (evil, line) in [
        ("https://evil.xy", r"[attachment: https\://evil.xy]"),
        ("www.evil.xy", r"[attachment: www\.evil.xy]"),
        ("ceo@evil.xy", r"[attachment: ceo\@evil.xy]"),
    ] {
        let m = message(&format!(
            r#"{{"id":"1","author":{{"id":"1001"}},"attachments":[{{"id":"2","filename":{}}}]}}"#,
            serde_json::to_string(evil).unwrap()
        ));
        let row = row_of(&m, &n, &all_on()).unwrap();
        assert_eq!(row.body, line);
        assert_eq!(row.attachments[0].name, evil);
    }
    // The same goes for what else makes such a line
    let m = message(
        r#"{"id":"1","author":{"id":"1001"},"sticker_items":[{"name":"s](x)"}],
                "poll":{"question":{"text":"q](http://evil)"}}}"#,
    );
    assert_eq!(
        row_of(&m, &n, &all_on()).unwrap().body,
        "[sticker: sx]\n[poll: qhttp\\://evil]"
    );
}

#[test]
fn a_body_is_made_of_what_the_message_had() {
    let n = names();
    let body = |json: &str| row_of(&message(json), &n, &all_on()).unwrap().body;
    assert_eq!(
        body(r#"{"id":"1","author":{"id":"1001"},"content":"hi <@1001>"}"#),
        "hi @Dan D"
    );
    // Empty content with an embed: its title and description, the first one's
    assert_eq!(
        body(
            r##"{"id":"1","author":{"id":"1001"},"embeds":[
                    {"title":"T","description":"D <#210>"},{"title":"other"}]}"##
        ),
        "T\nD #general"
    );
    assert_eq!(
        body(r#"{"id":"1","author":{"id":"1001"},"embeds":[{"url":"https://x"}]}"#),
        "[embed]"
    );
    // Words beside an embed: the words are what was written
    assert_eq!(
        body(r#"{"id":"1","author":{"id":"1001"},"content":"w","embeds":[{"title":"T"}]}"#),
        "w"
    );
    assert_eq!(
        body(
            r#"{"id":"1","author":{"id":"1001"},"message_snapshots":[
                    {"message":{"content":"from <@1099>","mentions":[{"id":"1099","username":"zed"}]}}]}"#
        ),
        "[forwarded]\nfrom @Former member"
    );
    assert_eq!(
        body(
            r#"{"id":"1","author":{"id":"1001"},"content":"look",
                    "attachments":[{"id":"2","filename":"a.png"},{"id":"3","filename":"b.png"}]}"#
        ),
        "look\n[attachment: a.png]\n[attachment: b.png]"
    );
    // A mention growing past the limit cuts cleanly
    let long = "\u{1F389}".repeat(8000);
    let got = body(&format!(
        r#"{{"id":"1","author":{{"id":"1001"}},"content":"{long}"}}"#
    ));
    assert!(got.len() <= IMPORT_BODY_BYTES);
    assert!(got.len() > IMPORT_BODY_BYTES - 4);
}

#[test]
fn anonymise_removes_id_and_name() {
    let m = message(
        r#"{"id":"1","author":{"id":"1099","username":"zed","global_name":"Zed Z"},"content":"x"}"#,
    );
    let row = row_of(&m, &names(), &all_on()).unwrap();
    assert_eq!(row.author, None);
    assert_eq!(row.author_name, FORMER_MEMBER);
    let wire = postcard::to_allocvec(&row).unwrap();
    assert!(!wire.windows(3).any(|w| w == b"zed" || w == b"Zed"));
    // A deleted account is the same
    let m = message(
        r#"{"id":"1","author":{"id":"456226577798135808","username":"Deleted User"},"content":"x"}"#,
    );
    let row = row_of(&m, &names(), &all_on()).unwrap();
    assert_eq!(
        (row.author, row.author_name.as_str()),
        (None, FORMER_MEMBER)
    );
    // A member is not
    let m = message(r#"{"id":"1","author":{"id":"1001","username":"dan"},"content":"x"}"#);
    let row = row_of(&m, &names(), &all_on()).unwrap();
    assert_eq!((row.author, row.author_name.as_str()), (Some(DAN), "Dan D"));
    // A bot that has left is not a person
    let m = message(r#"{"id":"1","author":{"id":"77","username":"oldbot","bot":true}}"#);
    let row = row_of(&m, &names(), &all_on()).unwrap();
    assert_eq!((row.author, row.author_name.as_str()), (Some(77), "oldbot"));
}

#[test]
fn anonymise_off_keeps_them() {
    let off = Names {
        anonymise: false,
        ..names()
    };
    let m = message(
        r#"{"id":"1","author":{"id":"1099","username":"zed","global_name":"Zed Z"},"content":"x"}"#,
    );
    let row = row_of(&m, &off, &all_on()).unwrap();
    assert_eq!((row.author, row.author_name.as_str()), (Some(ZED), "Zed Z"));
}

#[test]
fn a_webhook_goes_under_its_own_name_marked_and_no_id() {
    let m = message(
        r#"{"id":"1","webhook_id":"66","author":{"id":"66","username":"CI bot"},"content":"x"}"#,
    );
    let row = row_of(&m, &names(), &all_on()).unwrap();
    assert_eq!(
        (row.author, row.author_name.as_str()),
        (None, "CI bot (webhook)")
    );
    // The mark is never what the longest name leaves out
    let m = message(&format!(
        r#"{{"id":"1","webhook_id":"66","author":{{"id":"66","username":"{}"}},"content":"x"}}"#,
        "a".repeat(80)
    ));
    let row = row_of(&m, &names(), &all_on()).unwrap();
    assert_eq!(row.author_name.chars().count(), 64);
    assert!(row.author_name.ends_with("a (webhook)"));
}

#[test]
fn who_asked_to_be_out_gives_no_row_and_who_is_held_does() {
    let erased = Names {
        members: HashMap::new(),
        ..names()
    };
    let m = message(r#"{"id":"1","author":{"id":"1050","username":"l"},"content":"x"}"#);
    assert!(row_of(&m, &erased, &all_on()).is_none());
    // Held: their posts keep coming
    let held = Names {
        erased: HashSet::new(),
        held: HashSet::from([LEFT]),
        ..names()
    };
    let row = row_of(&m, &held, &all_on()).unwrap();
    assert_eq!(row.author, Some(LEFT));
    // Even under a webhook's name there is no id to drop by, so that one comes
    let hook = message(r#"{"id":"1","webhook_id":"1050","author":{"id":"1050"},"content":"x"}"#);
    assert!(row_of(&hook, &erased, &all_on()).is_some());
}

#[test]
fn system_messages_advance_high_with_no_row() {
    let n = names();
    for kind in [1, 2, 3, 6, 7, 8, 9, 18, 21] {
        let m = message(&format!(
            r#"{{"id":"1","type":{kind},"author":{{"id":"1001"}},"content":"x"}}"#
        ));
        assert!(row_of(&m, &n, &all_on()).is_none(), "type {kind}");
    }
    for kind in KEPT_KINDS {
        let m = message(&format!(
            r#"{{"id":"1","type":{kind},"author":{{"id":"1001"}},"content":"x"}}"#
        ));
        assert!(row_of(&m, &n, &all_on()).is_some(), "type {kind}");
    }
    // Unset reads as 0, as the docs say
    assert!(row_of(
        &message(r#"{"id":"1","author":{"id":"1001"}}"#),
        &n,
        &all_on()
    )
    .is_some());
}

#[test]
fn a_reply_says_what_it_answers() {
    let n = names();
    let m = message(
        r#"{"id":"2","type":19,"author":{"id":"1001"},"message_reference":{"message_id":"1"}}"#,
    );
    assert_eq!(row_of(&m, &n, &all_on()).unwrap().reply_to, Some(1));
    // A forward has a reference too, and answers nothing
    let m = message(
        r#"{"id":"2","type":0,"author":{"id":"1001"},"message_reference":{"message_id":"1","type":1}}"#,
    );
    assert_eq!(row_of(&m, &n, &all_on()).unwrap().reply_to, None);
}

#[test]
fn pins_and_reactions_follow_their_toggles() {
    let n = names();
    let m = message(
        r#"{"id":"1","author":{"id":"1001"},"pinned":true,"reactions":[
                {"count":3,"emoji":{"name":"👍"}},
                {"count":2,"emoji":{"id":"7","name":"pog"}},
                {"count":1,"emoji":{"id":"8","name":"other"}}]}"#,
    );
    let row = row_of(&m, &n, &all_on()).unwrap();
    assert!(row.pinned);
    let got: Vec<(&str, u32)> = row
        .reactions
        .iter()
        .map(|r| (r.emoji.as_str(), r.count))
        .collect();
    assert_eq!(got, [("\u{1F44D}", 3), (":pog_2:", 2), (":other:", 1)]);
    let off = ImportOptions {
        pins: false,
        reactions: false,
        ..all_on()
    };
    let row = row_of(&m, &n, &off).unwrap();
    assert!(!row.pinned);
    assert!(row.reactions.is_empty());
}

#[test]
fn a_row_is_clipped_to_what_the_relay_takes() {
    let n = names();
    let reactions: Vec<String> = (0..30)
        .map(|i| {
            format!(
                r#"{{"count":1,"emoji":{{"id":"{}","name":"{}"}}}}"#,
                900 + i,
                "x".repeat(40)
            )
        })
        .collect();
    let attachments: Vec<String> = (0..30)
        .map(|i| {
            format!(
                r#"{{"id":"{i}","filename":"{}","content_type":"{}"}}"#,
                "f".repeat(300),
                "m".repeat(100)
            )
        })
        .collect();
    let m = message(&format!(
        r#"{{"id":"1","author":{{"id":"1001"}},"reactions":[{}],"attachments":[{}]}}"#,
        reactions.join(","),
        attachments.join(",")
    ));
    let row = row_of(&m, &n, &all_on()).unwrap();
    assert_eq!(row.reactions.len(), MAX_REACTIONS);
    assert!(row.reactions.iter().all(|r| r.emoji.len() <= EMOJI_BYTES));
    assert_eq!(row.attachments.len(), MAX_ATTACHMENTS);
    assert!(row
        .attachments
        .iter()
        .all(|a| a.name.chars().count() <= 128));
    assert!(row.attachments.iter().all(|a| a.mime.chars().count() <= 64));
}

#[test]
fn attachment_record_has_no_url() {
    let m = message(
        r#"{"id":"1","author":{"id":"1001"},"content":"x","attachments":[{
                "id":"2","filename":"a.png","size":5,"content_type":"image/png",
                "url":"https://cdn.discordapp.com/attachments/1/2/a.png?ex=1&is=2&hm=3",
                "proxy_url":"https://media.discordapp.net/attachments/1/2/a.png"}]}"#,
    );
    let row = row_of(&m, &names(), &all_on()).unwrap();
    assert_eq!(row.attachments[0].id, 2);
    assert_eq!(row.attachments[0].bytes, 5);
    assert_eq!(row.attachments[0].mime, "image/png");
    let wire = postcard::to_allocvec(&row).unwrap();
    assert!(!wire.windows(4).any(|w| w == b"http"));
    let json = format!("{row:?}");
    assert!(
        !json.contains("http") && !json.contains("discordapp"),
        "{json}"
    );
}

fn blank(id: u64) -> String {
    format!(r#"{{"id":"{id}","type":0,"author":{{"id":"1001"}},"content":""}}"#)
}

fn page(rows: Vec<String>) -> Vec<Message> {
    parse(format!("[{}]", rows.join(",")).as_bytes()).unwrap()
}

#[test]
fn a_blank_first_page_stops_the_run() {
    let rows: Vec<String> = (0..100).map(blank).collect();
    assert!(page_is_blank(&page(rows)));
    // 96 of 100 is over the line, and 95 is not
    let mixed = |blanks: u64| {
        let mut rows: Vec<String> = (0..blanks).map(blank).collect();
        rows.extend((blanks..100).map(|id| {
            format!(r#"{{"id":"{id}","type":0,"author":{{"id":"1001"}},"content":"words"}}"#)
        }));
        page(rows)
    };
    assert!(page_is_blank(&mixed(96)));
    assert!(!page_is_blank(&mixed(95)));
    // A very quiet channel with one blank is still blank
    assert!(page_is_blank(&page(vec![blank(1)])));
}

#[test]
fn one_blank_message_among_real_ones_does_not() {
    let mut rows = vec![blank(0)];
    rows.extend((1..50).map(|id| {
        format!(r#"{{"id":"{id}","type":0,"author":{{"id":"1001"}},"content":"words"}}"#)
    }));
    assert!(!page_is_blank(&page(rows)));
    // Nothing to go on is not blank
    assert!(!page_is_blank(&[]));
    // System messages hold no content on any server, and say nothing either way
    let system: Vec<String> = (0..100)
        .map(|id| format!(r#"{{"id":"{id}","type":7,"author":{{"id":"1001"}}}}"#))
        .collect();
    assert!(!page_is_blank(&page(system)));
    // Everything that can stand in for words does
    for full in [
        r#""attachments":[{"id":"1"}]"#,
        r#""embeds":[{"title":"t"}]"#,
        r#""sticker_items":[{"name":"s"}]"#,
        r#""poll":{"question":{"text":"q"}}"#,
        r#""components":[{"type":1}]"#,
        r#""message_snapshots":[{"message":{"content":"c"}}]"#,
    ] {
        let m = format!(r#"{{"id":"1","type":0,"author":{{"id":"1001"}},{full}}}"#);
        assert!(!page_is_blank(&page(vec![m])), "{full}");
    }
}

/// With Message Content on, these hold nothing either. They say nothing either way, so
/// they count neither as blank nor as what a share of blanks is taken of.
#[test]
fn what_is_empty_of_itself_says_nothing_either_way() {
    for own in [
        r#","activity":{"type":1}"#,
        r#","flags":4"#,
        r#","flags":6"#,
    ] {
        let m = format!(r#"{{"id":"1","type":0,"author":{{"id":"1001"}},"content":""{own}}}"#);
        assert!(!page_is_blank(&page(vec![m.clone()])), "{own}");
        // Beside 19 blanks, those still are all of what counts
        let mut rows: Vec<String> = (0..19).map(blank).collect();
        rows.push(m);
        let rows = page(rows);
        assert!(page_is_blank(&rows), "{own}");
        assert!(!blank_page_proves_it(&rows), "{own}");
    }
    // Another flag says nothing of the kind, and the control is that it reads as blank
    let m = r#"{"id":"1","type":0,"author":{"id":"1001"},"content":"","flags":1}"#;
    assert!(page_is_blank(&page(vec![m.to_string()])));
}

#[test]
fn a_page_has_to_be_long_enough_to_prove_it_alone() {
    let rows = |n: u64| page((0..n).map(blank).collect());
    assert!(!blank_page_proves_it(&rows(19)));
    assert!(blank_page_proves_it(&rows(20)));
}

fn body_with(n: &Names, content: &str) -> String {
    rewrite(content, n, &[])
}

/// Their nick is theirs. What it says in someone else's row must stay words.
#[test]
fn a_name_cannot_change_how_a_body_is_drawn() {
    let named = |name: &str| Names {
        members: HashMap::from([(DAN, name.to_string())]),
        ..Names::default()
    };
    for (name, written) in [
        (
            "[Support](https://evil.xy)",
            r"@\[Support\]\(https\://evil.xy\)",
        ),
        ("`tick", r"@\`tick"),
        ("**bold**", r"@\*\*bold\*\*"),
        ("||spoiler||", r"@\|\|spoiler\|\|"),
        ("~~gone~~", r"@\~\~gone\~\~"),
        ("<b>", r"@\<b\>"),
        (r"back\slash", r"@back\\slash"),
        ("_alice_", r"@\_alice\_"),
        ("a_ b", r"@a\_ b"),
        // A bare address would be a link its author never wrote
        ("https://evil.xy", r"@https\://evil.xy"),
        ("HTTP://evil.xy", r"@HTTP\://evil.xy"),
        ("ftp://evil.xy", r"@ftp\://evil.xy"),
        ("www.evil.xy", r"@www\.evil.xy"),
        ("WWW.evil.xy", r"@WWW\.evil.xy"),
        ("see www.evil.xy", r"@see www\.evil.xy"),
        ("xwww.evil.xy", r"@xwww\.evil.xy"),
        // An address is a mailto link there (W1-37)
        ("ceo@evil.xy", r"@ceo\@evil.xy"),
        // The controls: nothing to say, and an `_` inside a name does nothing there
        ("Dan D", "@Dan D"),
        ("dan_d", "@dan_d"),
        ("é_ü", "@é_ü"),
        // Nor does a `.` or a `:` of no address
        ("dr. dan: ok", "@dr. dan: ok"),
        ("evil.xy", "@evil.xy"),
        ("www", "@www"),
        ("ww.dan", "@ww.dan"),
        ("a:/b", "@a:/b"),
        ("é.www", "@é.www"),
    ] {
        assert_eq!(body_with(&named(name), "<@1001>"), written, "{name}");
    }
    // Whoever a mention says it is, however it knows
    let bot = User {
        id: ZED,
        username: "[bot](https://evil.xy)".into(),
        bot: true,
        ..User::default()
    };
    assert_eq!(
        rewrite("<@1099>", &Names::default(), &[bot]),
        r"@\[bot\]\(https\://evil.xy\)"
    );
    // A role's name and a channel's alike. An emote's is a name to look up: it stays
    let mut n = Names::default();
    n.roles.insert(50, "[mods](x)".into());
    n.channels.insert(OPEN, "my_*room*".into());
    n.emotes.insert(7, "pog_2".into());
    assert_eq!(body_with(&n, "<@&50>"), r"@&\[mods\]\(x\)");
    assert_eq!(body_with(&n, "<#210>"), r"#my\_\*room\*");
    assert_eq!(body_with(&n, "<:pog:7>"), ":pog_2:");
    // Code is left as it was written
    assert_eq!(
        body_with(&named("[x](y)"), "`<@1001>` <@1001>"),
        r"`<@1001>` @\[x\]\(y\)"
    );
    // Who wrote a row is not drawn as Markdown, so that stays as they have it
    let m = message(r#"{"id":"1","type":0,"author":{"id":"1001"},"content":"x"}"#);
    let row = row_of(&m, &named("[x](y)"), &all_on()).unwrap();
    assert_eq!(row.author_name, "[x](y)");
}

#[test]
fn a_ban_of_someone_who_left_by_their_own_doing_still_goes() {
    let ban =
        |id: u64| -> Ban { parse(format!(r#"{{"user":{{"id":"{id}"}}}}"#).as_bytes()).unwrap() };
    let mut n = Names::default();
    n.add_excluded("1", true, true).unwrap();
    n.add_excluded("2", true, false).unwrap();
    n.add_excluded("3", false, true).unwrap();
    n.add_excluded("4", false, false).unwrap();
    assert!(ban_row(&ban(1), &n).is_some());
    assert!(ban_row(&ban(2), &n).is_some());
    // The controls: asked to be out, and a lifted ban
    assert!(ban_row(&ban(3), &n).is_none());
    assert!(ban_row(&ban(4), &n).is_none());
    assert!(ban_row(&ban(5), &n).is_some());
    // Left out, either way, on every other list
    assert!(n.erased.contains(&1) && n.held.contains(&2));
}

#[test]
fn someone_off_the_list_is_worth_asking_about_only_if_newer_than_it() {
    const LIST: u64 = 5000;
    let m = |json: &str| message(json);
    let by = |id: u64, author: &str| {
        m(&format!(
            r#"{{"id":"{id}","type":0,"author":{{"id":"{author}"}},"content":"x"}}"#
        ))
    };
    let mut n = names();
    n.list_read = LIST;
    assert!(n.may_have_joined_since(&by(LIST, "7")));
    assert!(!n.may_have_joined_since(&by(LIST - 1, "7")));
    // A member, someone erased, a bot, a webhook and a system message have no need
    assert!(!n.may_have_joined_since(&by(LIST, "1001")));
    assert!(!n.may_have_joined_since(&by(LIST, "1050")));
    let bot = r#"{"id":"5000","type":0,"author":{"id":"7","bot":true}}"#;
    assert!(!n.may_have_joined_since(&m(bot)));
    let hook = r#"{"id":"5000","type":0,"webhook_id":"9","author":{"id":"7"}}"#;
    assert!(!n.may_have_joined_since(&m(hook)));
    let join = r#"{"id":"5000","type":7,"author":{"id":"7"}}"#;
    assert!(!n.may_have_joined_since(&m(join)));
    // Nor once they are known
    let found: Member = parse(br#"{"nick":"Late"}"#).unwrap();
    n.add_late(&found, &zed_as(7));
    assert!(!n.may_have_joined_since(&by(LIST, "7")));
    let row = row_of(&by(LIST, "7"), &n, &all_on()).unwrap();
    assert_eq!((row.author, row.author_name.as_str()), (Some(7), "Late"));
    // Off, a row has its id anyway
    n.anonymise = false;
    assert!(!n.may_have_joined_since(&by(LIST, "8")));
}

fn zed_as(id: u64) -> User {
    User { id, ..zed() }
}

#[test]
fn bots_pending_and_excluded_are_never_sent() {
    let member = |json: &str| -> Member { parse(json.as_bytes()).unwrap() };
    let n = Names {
        erased: HashSet::from([LEFT]),
        held: HashSet::from([1051]),
        ..Names::default()
    };
    let row = member_row(
        &member(
            r#"{"user":{"id":"1001","username":"dan_d","global_name":"Dan D"},"nick":null,
                    "roles":["50","51"],"joined_at":"2021-04-20T21:20:30.000000+00:00"}"#,
        ),
        &n,
    )
    .unwrap();
    assert_eq!(row.dc_id, DAN);
    assert_eq!(row.username, "dan_d");
    assert_eq!(row.shown_as, "Dan D");
    assert_eq!(row.joined_at, 1_618_953_630);
    assert_eq!(row.roles, [50, 51]);
    // A nickname wins; a null join is 0
    let row = member_row(
        &member(
            r#"{"user":{"id":"1001","username":"dan_d","global_name":"Dan D"},"nick":"Danny"}"#,
        ),
        &n,
    )
    .unwrap();
    assert_eq!((row.shown_as.as_str(), row.joined_at), ("Danny", 0));
    // Nothing but the handle
    let row = member_row(&member(r#"{"user":{"id":"1001","username":"dan_d"}}"#), &n).unwrap();
    assert_eq!(row.shown_as, "");
    for never in [
        r#"{"user":{"id":"1002","username":"b","bot":true}}"#,
        r#"{"user":{"id":"1002","username":"p"},"pending":true}"#,
        r#"{"user":{"id":"1050","username":"erased"}}"#,
        r#"{"user":{"id":"1051","username":"held"}}"#,
        r#"{"roles":["50"]}"#,
    ] {
        assert!(member_row(&member(never), &n).is_none(), "{never}");
    }
    // Bans likewise, and a ban carries no name and no reason
    let ban = |json: &str| -> Ban { parse(json.as_bytes()).unwrap() };
    let row = ban_row(
        &ban(r#"{"user":{"id":"1001","username":"dan_d"},"reason":"spam"}"#),
        &n,
    )
    .unwrap();
    assert_eq!(row.dc_id, DAN);
    let wire = postcard::to_allocvec(&row).unwrap();
    assert!(wire.len() <= 10, "only the id: {} bytes", wire.len());
    assert!(ban_row(&ban(r#"{"user":{"id":"1050"}}"#), &n).is_none());
    assert!(ban_row(&ban(r#"{"reason":"no user"}"#), &n).is_none());
}

#[test]
fn a_roles_row_is_raw_bits_and_never_everyone_or_a_bots() {
    let role = |json: &str| -> Role { parse(json.as_bytes()).unwrap() };
    const GUILD: u64 = 9;
    let row = role_row(
        &role(
            r#"{"id":"5","name":"Admin","color":1,"colors":{"primary_color":2},
                    "position":3,"hoist":true,"permissions":"8"}"#,
        ),
        GUILD,
    )
    .unwrap();
    assert_eq!(row.color, 2);
    assert_eq!(row.permissions, 8);
    assert_eq!(row.position, 3);
    assert!(row.hoist);
    assert_eq!(
        role_row(&role(r#"{"id":"5","color":1}"#), GUILD)
            .unwrap()
            .color,
        1
    );
    assert!(role_row(&role(r#"{"id":"9"}"#), GUILD).is_none());
    assert!(role_row(
        &role(r#"{"id":"5","managed":true,"tags":{"bot_id":"7"}}"#),
        GUILD
    )
    .is_none());
    // Discord hands these out too, and to people
    for people in [
        r#"{"id":"5","managed":true,"tags":{"premium_subscriber":null}}"#,
        r#"{"id":"5","managed":true,"tags":{"integration_id":"7"}}"#,
        r#"{"id":"5","managed":true}"#,
    ] {
        assert!(role_row(&role(people), GUILD).is_some(), "{people}");
    }
    let long = format!(r#"{{"id":"5","name":"{}"}}"#, "\u{e9}".repeat(150));
    assert_eq!(
        role_row(&role(&long), GUILD).unwrap().name.chars().count(),
        100
    );
}
