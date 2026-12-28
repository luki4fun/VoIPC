import { test } from "node:test";
import assert from "node:assert/strict";
import {
  datedFileName,
  deviceModel,
  ISSUE_BASE,
  ISSUE_URL_MAX,
  issueUrl,
  issueUrlOk,
  redact,
  redactSections,
  systemLine,
  type KnownThing,
} from "./problem-report-rules.ts";

const KNOWN: KnownThing[] = [
  { kind: "server", values: ["voice.example.org", "voice.example.org:9987", "Friday Night"] },
  { kind: "server", values: ["203.0.113.7", "203.0.113.7:9987"] },
  { kind: "user", values: ["alice#1234", "alice"] },
  { kind: "user", values: ["Big Bob#0042", "Big Bob"] },
  { kind: "channel", values: ["Raid Night"] },
];

/** `redact` with no known values: the patterns alone. */
const shapes = (text: string) => redact(text, []);

test("known servers, people and channels become stable placeholders", () => {
  const log =
    "connected to voice.example.org:9987 as alice#1234\n" +
    "alice joined Raid Night with Big Bob\n" +
    "VOICE.EXAMPLE.ORG answered; Friday Night is the bookmark\n" +
    "203.0.113.7:9987 is the second server";
  assert.equal(
    redact(log, KNOWN),
    "connected to server-1 as user-1\n" +
      "user-1 joined channel-1 with user-2\n" +
      "server-1 answered; server-1 is the bookmark\n" +
      "server-2 is the second server",
  );
});

test("a known value inside a longer word stays: only whole words go", () => {
  assert.equal(redact("alice2 and malice and alice_x", KNOWN), "alice2 and malice and alice_x");
  // The control: the same name standing alone goes
  assert.equal(redact("and alice.", KNOWN), "and user-1.");
});

test("names keep their case; a server's host does not", () => {
  assert.equal(redact("Alice and ALICE", KNOWN), "Alice and ALICE");
  assert.equal(redact("Voice.Example.Org", KNOWN), "server-1");
});

test("two names that differ only in case are both blanked, a server's in any case still first", () => {
  const known: KnownThing[] = [
    { kind: "server", values: ["Nas"] },
    { kind: "user", values: ["Anna"] },
    { kind: "user", values: ["anna"] },
    { kind: "channel", values: ["ANNA", "nas"] },
  ];
  assert.equal(redact("Anna met anna in ANNA on nas", known), "user-1 met user-2 in channel-1 on server-1");
});

test("a name or an address behind a line break the log wrote out is blanked", () => {
  // As app_log.rs `one_line` writes them
  assert.equal(redact("closed: bye\\n alice from\\t 192.0.2.7\\n name=Bert", KNOWN), "closed: bye\\n user-1 from\\t <ip>\\n name=<blanked>");
});

test("a one-letter name is left alone", () => {
  assert.equal(redact("a b c", [{ kind: "user", values: ["a"] }]), "a b c");
});

test("the first thing that names a value keeps it", () => {
  const known: KnownThing[] = [
    { kind: "user", values: ["sam"] },
    { kind: "user", values: ["sam", "samuel"] },
  ];
  assert.equal(redact("sam samuel", known), "user-1 user-2");
});

test("addresses are blanked by their shape", () => {
  assert.equal(shapes("from 192.168.1.20 and 10.0.0.1:9987"), "from <ip> and <ip>:9987");
  assert.equal(shapes("bound [::]:9987, peer fe80::1ff:fe23:4567:890a%eth0"), "bound [<ip>]:9987, peer <ip>%eth0");
  assert.equal(shapes("v6 2001:db8:85a3:0:0:8a2e:370:7334 here"), "v6 <ip> here");
  assert.equal(shapes("dial relay.someone.net:4433 now"), "dial <host>:4433 now");
  assert.equal(shapes("see https://relay.someone.net/wt.json?x=1 and wss://h:1/x"), "see <url> and <url>");
  assert.equal(shapes("mail bob.smith+voip@mail.example.com"), "mail <email>");
});

test("home folders lose their owner's name and keep the rest", () => {
  assert.equal(
    shapes(String.raw`C:\Users\Robert\AppData\Roaming\VoIPC\logs\voipc.log`),
    String.raw`C:\Users\<user>\AppData\Roaming\VoIPC\logs\voipc.log`,
  );
  assert.equal(shapes(String.raw`"C:\\Users\\Robert\\x"`), String.raw`"C:\\Users\\<user>\\<path>"`);
  assert.equal(shapes("/home/robert/.config/VoIPC/logs"), "/home/<user>/.config/VoIPC/logs");
});

test("a home folder's owner can have a space, and what lies in it is the person's too", () => {
  assert.equal(
    shapes(String.raw`C:\Users\Max Mustermann\AppData\Roaming\VoIPC\settings.json does not read`),
    String.raw`C:\Users\<user>\AppData\Roaming\VoIPC\settings.json does not read`,
  );
  assert.equal(
    shapes(String.raw`Failed to open C:\Users\Max Mustermann\Music\Anna und ich.wav: not found`),
    String.raw`Failed to open C:\Users\<user>\<path>: not found`,
  );
  assert.equal(shapes(String.raw`C:\Users\Max`), String.raw`C:\Users\<user>`);
  assert.equal(shapes("cannot read /home/robert/Taxes 2025/letter.pdf: gone"), "cannot read /home/<user>/<path>: gone");
  assert.equal(shapes("/home/robert/.local/share/VoIPC/logs/voipc.log"), "/home/<user>/.local/share/VoIPC/logs/voipc.log");
});

test("a person's name without quotes goes to the next field", () => {
  assert.equal(shapes("signed in account=Max Mustermann server=x.org tries=2"), "signed in account=<blanked> server=<blanked> tries=2");
  assert.equal(shapes("left username=Max Mustermann"), "left username=<blanked>");
  // The control: a server's field ends at the space
  assert.equal(shapes("server=nas answered in 5 ms"), "server=<blanked> answered in 5 ms");
});

test("names in a script without spaces are found inside a sentence", () => {
  const known: KnownThing[] = [
    { kind: "user", values: ["田中"] },
    { kind: "user", values: ["林"] },
    { kind: "user", values: ["anna"] },
  ];
  assert.equal(redact("田中さんの声が出ない、林も", known), "user-1さんの声が出ない、user-2も");
  assert.equal(redact("annabel", known), "annabel");
});

test("in the person's own words a name counts however it is written", () => {
  assert.equal(redact("ALICE kicked Alice", KNOWN, true), "user-1 kicked user-1");
});

test("a server of one word is blanked with its port, a time is not", () => {
  assert.equal(shapes("Could not connect to nas:9987 (<ip>:9987): refused"), "Could not connect to <host>:9987 (<ip>:9987): refused");
  assert.equal(shapes("fingerprint changed for nas:9987."), "fingerprint changed for <host>:9987.");
  assert.equal(shapes("at 20:31 from 08:15:02 to frame:7"), "at 20:31 from 08:15:02 to frame:7");
  assert.equal(redact("connect to 203.0.113.7:9987", KNOWN), "connect to server-2");
});

test("an invite's code goes without its address too", () => {
  assert.equal(shapes("I used #join=Zm9vYmFy and #channel=Raid&p=secret"), "I used #<invite> and #<invite>");
});

test("a device keeps its model and loses its owner", () => {
  assert.equal(deviceModel("Anna's AirPods Pro"), "<user>'s AirPods Pro");
  assert.equal(deviceModel("Anna Marie’s iPhone Microphone"), "<user>'s iPhone Microphone");
  assert.equal(deviceModel("AirPods Pro von Anna"), "AirPods Pro von <user>");
  for (const keep of ["USB PnP Audio Device", "Headset (Jabra Evolve 65)", "HD Pro Webcam C920", "Built-in Audio Analog Stereo"]) {
    assert.equal(deviceModel(keep), keep);
  }
  // In the log lines as in the list of devices, and nowhere else in them
  assert.equal(
    shapes(`starting audio capture device="Anna's AirPods Pro" rate=48000`),
    `starting audio capture device="<user>'s AirPods Pro" rate=48000`,
  );
  assert.equal(
    shapes("WASAPI loopback: device=Speakers (Anna's AirPods Pro), rate=48000Hz, channels=2"),
    "WASAPI loopback: device=Speakers (<user>'s AirPods Pro), rate=48000Hz, channels=2",
  );
  assert.equal(shapes("the server's certificate"), "the server's certificate");
});

test("a wildcard certificate's name is a host too", () => {
  assert.equal(
    shapes('certificate not valid for name "192.0.2.5"; certificate is only valid for DnsName("*.example.org")'),
    'certificate not valid for name "<ip>"; certificate is only valid for DnsName("<host>")',
  );
  assert.equal(shapes("every *.json there"), "every *.json there");
});

test("the log's name fields are blanked, a placeholder in one kept", () => {
  assert.equal(
    shapes('joined name="carol" account=abc host=x.org:1 server=y addr=1.2.3.4:5 username=dave'),
    "joined name=<blanked> account=<blanked> host=<blanked> server=<blanked> addr=<blanked> username=<blanked>",
  );
  assert.equal(redact('host=voice.example.org name="alice#1234"', KNOWN), 'host=server-1 name="user-1"');
  // The call moved between two servers, one a single word that no shape tells (seat.rs)
  assert.equal(shapes('voice moved to another server from=Some("nas:9987") to=nas:9987'), "voice moved to another server from=<blanked> to=<blanked>");
  // A field whose name only ends the same is not one of them
  assert.equal(shapes("file_name=report.txt codec_name=h264"), "file_name=report.txt codec_name=h264");
});

test("versions, figures, codecs, ids and times stay", () => {
  const keep = [
    "VoIPC 1.17.0-rc.2 · a1b2c3d · built 2026-12-17 20:31",
    "2026-12-17T20:31:05.123Z  INFO voipc_client_lib::network::camera: drawn 59.8 fps of 60",
    "share 1920x1080 at 60 fps, H264 (avc1.640033), Vp8, H265 hev1.1.6.L153.B0",
    "user_id 4242 tile 0xFFFFFF01 gpu 10de:2786 offset 0x00000000000a1b2c",
    "WebView 131.0.2903.112, Windows 11 Pro 24H2, build 26100.2605",
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/131.0.0.0 Safari/537.36",
    "voipc-client.exe version 1.17.0.0 crashed in nvEncodeAPI64.dll 32.0.15.6094",
    "panicked at client/src-tauri/src/network.rs:1234:56 and lib.rs:86:5",
    "at 20:31:05 and 00:00:01.500, protocol 28",
    "ANGLE (NVIDIA, NVIDIA GeForce RTX 4070 (0x00002786) Direct3D11 vs_5_0 ps_5_0, D3D11)",
  ];
  for (const line of keep) assert.equal(shapes(line), line);
});

test("a host name is blanked by its shape, file names and versions stay", () => {
  // transport.rs: a server typed once whose lookup failed is no longer a known one
  assert.equal(
    shapes("connecting failed: Could not resolve voip.example.org: failed to lookup address information"),
    "connecting failed: Could not resolve <host>: failed to lookup address information",
  );
  assert.equal(shapes("Timed out resolving voip.example.org server=<blanked>"), "Timed out resolving <host> server=<blanked>");
  assert.equal(
    shapes("edge link down: Could not resolve the edge edge-fra1.cdn-provider.net: no"),
    "edge link down: Could not resolve the edge <host>: no",
  );
  assert.equal(
    shapes('voice moved from=Some("relay.my-server.de") to="chat.example.net:4433"'),
    'voice moved from=<blanked> to=<blanked>',
  );
  assert.equal(shapes("a host VOIP.Example.ORG. And more"), "a host <host>. And more");
  const keep = [
    "voipc-client.exe and msedgewebview2.exe crashed in nvEncodeAPI64.dll",
    String.raw`settings.json beside voipc.previous.log in C:\Users\<user>\AppData\Roaming\VoIPC\logs\voipc.log`,
    "panicked at client/src-tauri/src/network/camera_view/share_first.rs:41:9",
    "H264 (avc1.640033), VoIPC 1.17.0, Chrome/131.0.0.0, e.g. this, i.e. that",
    "libvpl.so.2 and libva.so, a tauri.conf.json, the page's index.html, a picture.png",
    "no org.freedesktop.portal.Camera on the bus; data in /data/user/0/com.voipc.app/files",
  ];
  for (const line of keep) assert.equal(shapes(line), line);
});

test("the word after resolve is a host, a single-label one too", () => {
  assert.equal(shapes("Could not resolve nas: failed to lookup"), "Could not resolve <host>: failed to lookup");
  assert.equal(shapes("Timed out resolving localhost"), "Timed out resolving <host>");
  assert.equal(shapes('could not resolve "nas".'), 'could not resolve "<host>".');
  // A placeholder there stays, and so do the words that are no host
  assert.equal(redact("Could not resolve voice.example.org: no", KNOWN), "Could not resolve server-1: no");
  assert.equal(shapes("Could not resolve 192.168.1.20: no"), "Could not resolve <ip>: no");
  assert.equal(shapes("Failed to resolve path: not found"), "Failed to resolve path: not found");
  assert.equal(shapes("the promise resolved to nothing"), "the promise resolved to nothing");
  // The control: the same word anywhere else stays
  assert.equal(shapes("the nas answered"), "the nas answered");
});

test("Rust's Debug form of a message has its name fields blanked", () => {
  // compat.rs logs an unexpected ServerMessage with {:?}
  assert.equal(
    shapes(
      'unexpected message during auth: UserJoined { user_id: 5, username: "carol#0001", channel_name: "Raid", display_name: Some("Carol") }',
    ),
    "unexpected message during auth: UserJoined { user_id: 5, username: <blanked>, channel_name: <blanked>, display_name: <blanked> }",
  );
  assert.equal(
    shapes(String.raw`ChannelList { names: ["a", "b \" c"], server_version: "1.17.0" }`),
    'ChannelList { names: <blanked>, server_version: "1.17.0" }',
  );
  assert.equal(redact('Hello { name: "alice#1234" }', KNOWN), 'Hello { name: "user-1" }');
});

test("a long hex run is blanked: a key never reaches a report", () => {
  const key = "05" + "ab12cd34".repeat(8);
  assert.equal(
    shapes(`Identity key ${key} is not trusted for remote address user_5.1`),
    "Identity key <hex> is not trusted for remote address user_5.1",
  );
  assert.equal(shapes(`base key: ${key.toUpperCase()}, counter 3`), "base key: <hex>, counter 3");
  // A certificate's fingerprint as transport.rs writes it: public scan data finds the server by it
  const print = "3F:A1:0B:22:".repeat(8).slice(0, -1);
  assert.equal(shapes(`(remembered SHA-256 ${print}; offered SHA-256 ${print})`), "(remembered SHA-256 <hex>; offered SHA-256 <hex>)");
  // Shorter ones are ids and offsets, and stay
  const short = "offset 0x00000000000a1b2c build a1b2c3d hash 0123456789abcdef0123456789abcde";
  assert.equal(shapes(short), short);
});

test("the app's own name is never a known name", () => {
  const known: KnownThing[] = [{ kind: "server", values: ["VoIPC", "voip.example.org"] }];
  assert.equal(
    redact("VoIPC 1.17.0: voipc-client.exe on voip.example.org", known),
    "VoIPC 1.17.0: voipc-client.exe on server-1",
  );
});

test("known names are blanked only in the parts that can carry them", () => {
  const known: KnownThing[] = [
    { kind: "server", values: ["voip.example.org", "VoIPC"] },
    { kind: "user", values: ["Max#0042", "Max"] },
    { kind: "channel", values: ["Windows"] },
    { kind: "channel", values: ["Voice"] },
    { kind: "channel", values: ["Page"] },
  ];
  const text = redactSections(
    [
      { title: "System", lines: ["OS: Windows 11 Pro 24H2, build 26100.2605"], names: false },
      { title: "Call", lines: ['Voice: {"rtt_ms":31}'], names: false },
      {
        title: "Crashes of VoIPC and its WebView",
        lines: ["voipc-client.exe version 1.17.0 crashed in nvwgf2umx.dll, Max frame 41 ms"],
        names: false,
      },
      { title: "App log, this run", lines: ["Max joined Windows on voip.example.org", "decoder at Max frame"], names: true },
      { title: "Page warnings and errors", lines: ["Max left Voice"], names: true },
      { title: "Empty", lines: [], names: true },
    ],
    known,
  );
  assert.equal(
    text,
    [
      "== System ==\nOS: Windows 11 Pro 24H2, build 26100.2605\n",
      '== Call ==\nVoice: {"rtt_ms":31}\n',
      "== Crashes of VoIPC and its WebView ==\nvoipc-client.exe version 1.17.0 crashed in nvwgf2umx.dll, Max frame 41 ms\n",
      "== App log, this run ==\nuser-1 joined channel-1 on server-1\ndecoder at user-1 frame\n",
      "== Page warnings and errors ==\nuser-1 left channel-2\n",
      "== Empty ==\n(none)\n",
    ].join("\n"),
  );
  // The shapes are blanked in every part
  assert.equal(
    redactSections([{ title: "System", lines: ["Could not resolve nas at 192.168.1.20"], names: false }], known),
    "== System ==\nCould not resolve <host> at <ip>\n",
  );
});

test("a dotted quad after the word server is an address, not a version", () => {
  assert.equal(shapes("server 1.2.3.4 answered"), "server <ip> answered");
  assert.equal(shapes("version 1.2.3.4"), "version 1.2.3.4");
});

test("a big roster stays quick", () => {
  const known: KnownThing[] = Array.from({ length: 20_000 }, (_, i) => ({ kind: "user", values: [`person${i}#${String(i % 10_000).padStart(4, "0")}`] }));
  const text = "a line of the log with person123#0123 in it\n".repeat(10_000);
  const start = performance.now();
  const out = redact(text, known);
  assert.ok(!out.includes("person123"));
  // A scan per known name took 4.8 s here; the lookup by length takes 40 ms
  assert.ok(performance.now() - start < 1000, `${performance.now() - start} ms`);
});

test("issueUrl fills the form's fields, encoded, and never more", () => {
  const url = issueUrl("problem-report.yml", {
    title: "Share freezes & stutters",
    version: "1.17.0",
    system: "Windows 11 Pro 24H2 · RTX 4070",
  });
  assert.equal(
    url,
    `${ISSUE_BASE}problem-report.yml&title=Share%20freezes%20%26%20stutters&version=1.17.0` +
      "&system=Windows%2011%20Pro%2024H2%20%C2%B7%20RTX%204070",
  );
  assert.ok(issueUrlOk(url));
  const check = issueUrl("performance-check.yml", { title: "Performance check", version: "1.17.0", system: "x", summary: "PASS" });
  assert.ok(check.endsWith("&summary=PASS"), check);
  assert.ok(issueUrlOk(check));
});

test("issueUrl cuts the title first to stay under 2 KB", () => {
  const url = issueUrl("problem-report.yml", { title: "ü".repeat(3000), version: "1.17.0", system: "Linux" });
  assert.ok(url.length <= ISSUE_URL_MAX, `${url.length}`);
  assert.ok(url.endsWith("&version=1.17.0&system=Linux"), "version and system whole");
  assert.ok(url.includes(encodeURIComponent("…")), "says where it was cut");
  // Then the system, when the title alone is not enough
  const both = issueUrl("problem-report.yml", { title: "t".repeat(3000), version: "1.17.0", system: "s".repeat(3000) });
  assert.ok(both.length <= ISSUE_URL_MAX && both.length > ISSUE_URL_MAX - 10, `${both.length}`);
  assert.ok(issueUrlOk(both));
});

test("issueUrlOk refuses anything the page would not make", () => {
  for (const url of [
    "https://example.org/",
    "https://github.com/someone/VoIPC/issues/new?template=problem-report.yml",
    `${ISSUE_BASE}other.yml`,
    `${ISSUE_BASE}problem-report.yml.evil`,
    `${ISSUE_BASE}problem-report.yml&x=https://e.org`,
    `${ISSUE_BASE}problem-report.yml#x`,
    `${ISSUE_BASE}problem-report.yml&title=a b`,
    `${ISSUE_BASE}problem-report.yml&title=${"a".repeat(ISSUE_URL_MAX)}`,
  ]) {
    assert.equal(issueUrlOk(url), false, url);
  }
  assert.equal(issueUrlOk(`${ISSUE_BASE}problem-report.yml`), true);
});

test("systemLine and the file name", () => {
  assert.equal(systemLine({ os: "Arch Linux", gpu: null, webview: " WebKitGTK 2.48.1 " }), "Arch Linux · WebKitGTK 2.48.1");
  assert.equal(datedFileName("voipc-report", new Date(2026, 11, 7, 9, 5)), "voipc-report-2026-12-07-0905.txt");
});
