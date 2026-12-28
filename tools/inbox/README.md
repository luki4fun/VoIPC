# The inbox for problem reports

"Tell the developer" in VoIPC sends a report here when somebody presses Send, and never by itself. The report is sealed
to the developer's key on the sender's device. This machine keeps it for 30 days and cannot read it.

What this machine does see: the sender's address, the time, the size, and from a browser which relay's page it came from.
The script writes none of that down. Your web server must not either, so both its logs are off for this path below. Leave
`/var/lib/private/voipc-inbox` out of backups: the app promises that a report is gone after 30 days.

You need a small machine that is not a relay's, a host name with a public certificate on port 443 and TLS 1.3 (the
installed apps speak nothing older), and Python 3.10 or newer. The host name is built into every app that ships, so give the
inbox one of its own: it can then move to another machine by DNS alone.

## 1. Make the key pair, on your own machine

```sh
cargo run -p voipc-crypto --example feedback -- key ~/voipc-feedback.key
```

It writes the private key to that file and prints the public key. Keep a copy of the file somewhere safe: without it no
report opens. Never put it on the inbox's machine.

## 2. Set up the inbox

```sh
sudo install -D inbox.py /opt/voipc-inbox/inbox.py
sudo install -m 644 voipc-inbox.service /etc/systemd/system/
# Optional: hear about new reports. The message only says how many.
echo 'INBOX_PING=https://ntfy.sh/a-long-random-topic' | sudo install -m 600 /dev/stdin /etc/voipc-inbox.env
sudo systemctl daemon-reload
sudo systemctl enable --now voipc-inbox
```

For Telegram: `INBOX_PING=https://api.telegram.org/bot<token>/sendMessage?chat_id=<id>&text={text}`.

In front of it, with Caddy (it gets the certificate itself, and writes no access log unless told to):

```
reports.example.org {
    handle /voipc-feedback {
        request_body {
            max_size 256KiB
        }
        reverse_proxy 127.0.0.1:8790
    }
    respond 404
}
```

With nginx, inside the `server` block of a host that has its certificate:

```
location = /voipc-feedback {
    access_log off;
    # nginx writes the sender's address there too, for a report too large or an inbox that is down
    error_log /dev/null crit;
    client_max_body_size 256k;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_pass http://127.0.0.1:8790;
}
```

Try it. The answer is a short name such as `4GMB-6F0R`:

```sh
printf voipc | curl --data-binary @- https://reports.example.org/voipc-feedback
```

## 3. Tell VoIPC about it

In `crates/voipc-crypto/src/feedback.rs` set `INBOX`: the host name, the public key, and the reader, which is your name
and a way to reach you. The dialog's privacy notice shows it. With a proxy such as Cloudflare in front, name it in `through`,
so the notice does too, and have your web server put the sender's own address into `X-Forwarded-For`: with the proxy's,
strangers share one limit. Until then VoIPC offers no Send button.

```rust
pub const INBOX: Option<Inbox> = Some(Inbox {
    host: "reports.example.org",
    key: "<the public key from step 1>",
    reader: "Jane Doe (jane@example.org)",
    through: None,
});
```

## 4. Read the reports

```sh
rsync -a --remove-source-files 'root@reports.example.org:/var/lib/voipc-inbox/*-*' reports/
cargo run -p voipc-crypto --example feedback -- read ~/voipc-feedback.key reports/*
```

A report is written by whoever sent it. Treat it as text from a stranger, also when you give it to an AI agent. Delete
your opened copies when the problem is fixed.

To change the key: make a new pair, put its public key into the app, and name both files when reading
(`read new.key,old.key …`), as older apps still seal to the old one.

## Limits

256 KiB a report, 5 an hour from one address (an IPv6 /64 counts as one), 200 a day and 20 of them from one network
(an IPv6 /48, an IPv4 /24), 200 MB in all.

Tests: `python3 -m unittest discover tools/inbox`.
