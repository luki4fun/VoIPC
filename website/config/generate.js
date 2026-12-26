// The setup page's generator: answers in, the relay's files and a setup script out.
//
// No DOM and no network. The page (config/ui.js) calls it in the browser, and
// tools/tasks/site-config.mjs calls it in node to write the fixtures the relay's
// own test loads (crates/voipc-server/src/site_config_tests.rs). Keys, defaults
// and limits come from config/schema.json; nothing about them is repeated here.
//
// Secrets are never made here. Every one is written as <generate>, which the
// relay refuses wherever a secret goes, and setup.sh replaces each with its own
// `openssl rand -hex 32` on the server.
(function (root, factory) {
  var api = factory();
  if (typeof module === "object" && module.exports) module.exports = api;
  else root.VoipcConfig = api;
})(typeof self !== "undefined" ? self : this, function () {
  "use strict";

  const GENERATE = "<generate>";
  const U32 = 4294967295;
  const SITE = "https://voipc.l4f.cc/config.html";
  const REPO = "https://github.com/luki4fun/voipc";
  const IMAGE = "ghcr.io/luki4fun/voipc-server";
  const EXAMPLE_ADDRESS = "voice.example.org";
  const TARGETS = ["systemd", "docker", "folder"];
  /** Columns a generated line keeps to: the console shows 74 unwrapped at 1440 px. */
  const WIDTH = 72;
  const CERTS = ["letsencrypt", "selfsigned", "own"];

  // ── Answers ──────────────────────────────────────────────────────────

  /** The answers a visitor starts from: Quick's defaults. */
  function start() {
    return {
      address: "",
      target: "systemd",
      cert: "letsencrypt",
      ownCert: "",
      ownKey: "",
      preset: "starter",
      providers: [],
      edges: [],
      everyKey: false,
      // A fixed admin token, made by setup.sh: one that does not change at every start
      values: { admin_token: GENERATE },
    };
  }

  const defsCache = new WeakMap();
  function defs(schema) {
    let map = defsCache.get(schema);
    if (!map) {
      map = new Map(schema.keys.map((d) => [d.key, d]));
      defsCache.set(schema, map);
    }
    return map;
  }

  function same(a, b) {
    return JSON.stringify(a) === JSON.stringify(b);
  }

  function presetOf(schema, id) {
    return schema.presets.find((p) => p.id === id) || null;
  }

  // ── Addresses ────────────────────────────────────────────────────────

  function isIpv4(s) {
    const parts = s.split(".");
    return parts.length === 4 && parts.every((p) => /^\d{1,3}$/.test(p) && Number(p) <= 255);
  }

  function isIpv6(s) {
    if (!/^[0-9A-Fa-f:.]+$/.test(s) || s.indexOf(":") < 0) return false;
    const halves = s.split("::");
    if (halves.length > 2) return false;
    const groups = (h) => (h ? h.split(":") : []);
    const all = groups(halves[0]).concat(halves.length === 2 ? groups(halves[1]) : []);
    const last = all[all.length - 1] || "";
    const v4tail = last.indexOf(".") >= 0;
    if (v4tail && !isIpv4(last)) return false;
    const hex = v4tail ? all.slice(0, -1) : all;
    if (!hex.every((g) => /^[0-9A-Fa-f]{1,4}$/.test(g))) return false;
    const count = hex.length + (v4tail ? 2 : 0);
    return halves.length === 2 ? count < 8 : count === 8;
  }

  function isHostname(s) {
    if (s.length > 253) return false;
    return s.split(".").every((l) => /^[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?$/.test(l));
  }

  /** What the address is: "domain", "name" (one label, like localhost),
   *  "ipv4", "ipv6", or why it is not one. */
  function addressKind(raw) {
    const s = (raw || "").trim();
    if (!s) return { kind: "empty" };
    if (/^[a-z]+:\/\//i.test(s) || s.indexOf("/") >= 0) {
      return { kind: "bad", text: "Just the name or address, without https:// or a path." };
    }
    const bare = s.replace(/^\[(.*)\]$/, "$1");
    if (isIpv4(bare)) return { kind: "ipv4", host: bare };
    if (isIpv6(bare)) return { kind: "ipv6", host: bare };
    if (/:\d+$/.test(s)) {
      return { kind: "bad", text: "Without the port: it is set under Advanced, Network." };
    }
    if (isHostname(s)) return { kind: s.indexOf(".") > 0 ? "domain" : "name", host: s.toLowerCase() };
    return { kind: "bad", text: "That is not a domain name or an IP address." };
  }

  function hostOf(a) {
    const k = addressKind(a.address);
    return k.host || EXAMPLE_ADDRESS;
  }

  /** host:port as an app or a URL takes it: an IPv6 address in brackets. */
  function hostPort(host, port) {
    return (host.indexOf(":") >= 0 ? "[" + host + "]" : host) + ":" + port;
  }

  // ── What goes where ──────────────────────────────────────────────────

  /** Paths on the server, per way of running it. */
  function layout(a) {
    const host = hostOf(a);
    const t = a.target;
    const own = a.cert === "own";
    if (t === "docker") {
      return {
        dir: "/srv/voipc",
        toml: "/srv/voipc/server.toml",
        settings: "/srv/voipc/server_settings.json",
        env: "/etc/voipc/voipc.env",
        // The container sees /srv/voipc as /data, its working directory
        cert: "cert.pem",
        key: "key.pem",
      };
    }
    if (t === "folder") {
      return {
        dir: ".",
        toml: "server.toml",
        settings: "server_settings.json",
        env: "voipc.env",
        cert: own ? a.ownCert.trim() : "certs/server.crt",
        key: own ? a.ownKey.trim() : "certs/server.key",
      };
    }
    const le = a.cert === "letsencrypt";
    return {
      dir: "/var/lib/voipc",
      toml: "/etc/voipc/server.toml",
      settings: "/var/lib/voipc/server_settings.json",
      env: "/etc/voipc/voipc.env",
      cert: own ? a.ownCert.trim() : le ? "/etc/letsencrypt/live/" + host + "/fullchain.pem" : "/etc/voipc/cert.pem",
      key: own ? a.ownKey.trim() : le ? "/etc/letsencrypt/live/" + host + "/privkey.pem" : "/etc/voipc/key.pem",
      bin: a.values && a.values["update.enabled"] ? "/var/lib/voipc/bin/voipc-server" : "/usr/local/bin/voipc-server",
    };
  }

  /** Every key's value: its default, then the preset's, then the visitor's, then
   *  what the answers decide (the certificate's paths, the edges). */
  function effective(schema, a) {
    const v = {};
    for (const d of schema.keys) v[d.key] = d.default === undefined ? null : JSON.parse(JSON.stringify(d.default));
    const preset = presetOf(schema, a.preset);
    if (preset) for (const k of Object.keys(preset.settings)) v[k] = preset.settings[k];
    const values = a.values || {};
    for (const k of Object.keys(values)) if (k in v) v[k] = values[k];
    const where = layout(a);
    v.cert_path = where.cert;
    v.key_path = where.key;
    const edges = {};
    for (const name of a.edges || []) edges[name] = GENERATE;
    v["pool.edges"] = edges;
    return v;
  }

  /** Whether a key is read at all, given the others. */
  function active(def, v, a) {
    switch (def.when) {
      case "accounts":
        return v["accounts.mode"] !== "off";
      case "files":
        return v["files.enabled"] === true;
      case "emotes":
        return v["emotes.enabled"] === true;
      case "edges":
        return (a.edges || []).length > 0;
      default:
        return true;
    }
  }

  // ── Checks: what the relay refuses, and what it only warns of ───────

  /** Whether two directories are one, or one is inside the other (config.rs `nested`). */
  function nested(x, y) {
    const norm = (s) =>
      s
        .trim()
        .split("/")
        .filter((c) => c !== "" && c !== ".")
        .join("/");
    const p = norm(x);
    const q = norm(y);
    const within = (inner, outer) => outer === "" || inner === outer || inner.startsWith(outer + "/");
    return within(p, q) || within(q, p);
  }

  /** A name the apps would take for an address (profile-rules.ts), so show none. */
  function looksLikeAddress(word) {
    const host = word.replace(/:\d+$/, "");
    if (host.indexOf(":") >= 0 && isIpv6(host.replace(/^\[|\]$/g, ""))) return true;
    const labels = host.split(".");
    if (labels.length < 2 || !labels.every((l) => /^[A-Za-z0-9-]+$/.test(l))) return false;
    if (labels.length === 4 && labels.every((l) => /^\d+$/.test(l))) return true;
    return /^[A-Za-z]{2,}$/.test(labels[labels.length - 1]);
  }

  // eslint-disable-next-line no-control-regex
  const CONTROL = /[\u0000-\u001f\u007f]/;

  function check(schema, a) {
    const errors = [];
    const warnings = [];
    const err = (key, text) => errors.push({ key, text });
    const warn = (key, text) => warnings.push({ key, text });
    const v = effective(schema, a);
    const kind = addressKind(a.address);

    if (TARGETS.indexOf(a.target) < 0) err("target", "Choose where the relay runs.");
    if (CERTS.indexOf(a.cert) < 0) err("cert", "Choose a certificate.");
    if (kind.kind === "empty") err("address", "The name or address people will type, like " + EXAMPLE_ADDRESS + ".");
    else if (kind.kind === "bad") err("address", kind.text);

    if (a.cert === "letsencrypt") {
      if (a.target === "folder") {
        err("cert", "Let's Encrypt needs root and a service: choose a service or Docker, or a self-signed certificate to try it.");
      } else if (kind.kind === "ipv4" || kind.kind === "ipv6" || kind.kind === "name") {
        err("cert", "Let's Encrypt needs a domain name that points at this server, not an IP address.");
      }
    }
    if (a.cert === "own") {
      for (const [field, label] of [
        ["ownCert", "certificate"],
        ["ownKey", "key"],
      ]) {
        const p = (a[field] || "").trim();
        if (!p) err(field, "The path of the " + label + " file on the server.");
        else if (p.indexOf("'") >= 0 || CONTROL.test(p)) err(field, "A path without quotes or line breaks.");
        else if (a.target === "docker" && p.charAt(0) !== "/") err(field, "A full path on the host: setup.sh copies it into /srv/voipc.");
      }
    }
    if (a.preset !== "none" && !presetOf(schema, a.preset)) err("preset", "Choose a channel layout.");

    for (const d of schema.keys) {
      if (d.deprecated || d.key === "cert_path" || d.key === "key_path") continue;
      const x = v[d.key];
      const on = active(d, v, a);
      if (d.type === "edges") continue;
      if (d.type === "secret") {
        if (x !== null && x !== GENERATE) err(d.key, "Made by setup.sh on the server, or unset.");
        continue;
      }
      if (x === null) continue;
      if (d.type === "int") {
        if (typeof x !== "number" || !Number.isInteger(x)) {
          err(d.key, "A whole number.");
          continue;
        }
        if (!on) continue;
        const min = d.min === undefined ? 0 : d.min;
        const max = d.max === undefined ? U32 : d.max;
        if (x < min || x > max) err(d.key, d.max === undefined ? "At least " + min + "." : min + " to " + max + ".");
        if (d.atLeast && x < v[d.atLeast]) err(d.key, "At least " + d.atLeast.split(".").pop() + " (" + v[d.atLeast] + ").");
        if (d.atMost && x > v[d.atMost]) err(d.key, "At most " + d.atMost.replace(".", " ") + " (" + v[d.atMost] + ").");
        continue;
      }
      if (d.type === "bool") {
        if (typeof x !== "boolean") err(d.key, "On or off.");
        continue;
      }
      if (d.type === "enum") {
        if (d.values.indexOf(x) < 0) err(d.key, "One of " + d.values.join(", ") + ".");
        continue;
      }
      // string, path, url
      if (typeof x !== "string") {
        err(d.key, "Text.");
        continue;
      }
      if (CONTROL.test(x)) err(d.key, "One line, without control characters.");
      if (x.indexOf(GENERATE) >= 0) err(d.key, GENERATE + " marks a secret; it cannot go here.");
      if (!on) continue;
      if (d.nonEmpty && !x.trim()) err(d.key, "Name a directory.");
      if (d.type === "url" && x && !/^https:\/\/[^/\s]+$/.test(x)) {
        err(d.key, "Like https://" + EXAMPLE_ADDRESS + ":9987, with no path or trailing slash.");
      }
      if (d.warnMaxLength && x.trim() && [...x.trim()].length > d.warnMaxLength) {
        warn(d.key, "Over " + d.warnMaxLength + " characters: the apps show no name.");
      }
    }

    const nameDef = defs(schema).get("server_name");
    const name = v.server_name;
    if (nameDef && typeof name === "string" && name.trim().split(/\s+/).some(looksLikeAddress)) {
      warn("server_name", "Shaped like an address: the apps show no name.");
    }

    const edges = a.edges || [];
    const edgeDef = defs(schema).get("pool.edges");
    const seen = new Set();
    for (const n of edges) {
      const ok = n.length >= 1 && n.length <= edgeDef.nameMaxLength && /^[a-z0-9-]+$/.test(n);
      if (!ok) err("pool.edges", "An edge's name is 1 to " + edgeDef.nameMaxLength + " of a-z, 0-9 and -: " + JSON.stringify(n) + ".");
      if (seen.has(n)) err("pool.edges", "Two edges are called " + n + ".");
      seen.add(n);
    }

    const rule = (id) => schema.rules.find((r) => r.id === id).text;
    if (v["files.enabled"] && v["files.max_age_hours"] * 60 < v["files.cache_mins"]) err("files.max_age_hours", rule("files-age"));
    if (v["emotes.enabled"] && typeof v["emotes.dir"] === "string" && nested(v["emotes.dir"], v["files.dir"] || "")) {
      err("emotes.dir", rule("emotes-dir"));
    }
    if (v["update.enabled"] && a.target === "docker") err("update.enabled", rule("update-container"));
    if (v.tcp_port !== v.udp_port && (v["files.enabled"] || v.tcp_fallback)) warn("udp_port", rule("ports-differ"));
    if (v["accounts.mode"] !== "off" && /^sqlite:/.test(v["accounts.database"] || "") && v.max_users > 10000) {
      warn("accounts.database", rule("sqlite-big"));
    }
    if (v["accounts.mode"] !== "off" && v["accounts.public_url"]) {
      if (a.cert === "selfsigned") warn("accounts.public_url", rule("public-url-cert"));
      if (!(a.providers || []).length) warn("accounts.public_url", rule("public-url-providers"));
    }
    if (a.preset === "roleplay" && v.game_token === null) {
      err("game_token", "The roleplay preset needs a game token: its in-game channel is driven by the game server.");
    }
    if (a.target === "folder" && (v.tcp_port < 1024 || v.udp_port < 1024)) {
      warn("tcp_port", "Ports under 1024 need root: in a folder, the relay runs as you.");
    }
    return { errors, warnings };
  }

  // ── Writing the files ────────────────────────────────────────────────

  function tomlString(s) {
    let out = '"';
    for (const ch of s) {
      const c = ch.codePointAt(0);
      if (ch === '"') out += '\\"';
      else if (ch === "\\") out += "\\\\";
      else if (c < 0x20 || c === 0x7f) out += "\\u" + c.toString(16).padStart(4, "0");
      else out += ch;
    }
    return out + '"';
  }

  function tomlValue(x) {
    if (typeof x === "string") return tomlString(x);
    if (typeof x === "boolean" || typeof x === "number") return String(x);
    throw new Error("no TOML for " + JSON.stringify(x));
  }

  function tomlKey(k) {
    return /^[A-Za-z0-9_-]+$/.test(k) ? k : tomlString(k);
  }

  /** Comment lines, wrapped near 96 columns. */
  function comment(text, width) {
    const words = text.split(/\s+/).filter(Boolean);
    const lines = [];
    let line = "#";
    for (const w of words) {
      if (line.length + 1 + w.length > (width || WIDTH) && line !== "#") {
        lines.push(line);
        line = "#";
      }
      line += " " + w;
    }
    if (line !== "#") lines.push(line);
    return lines;
  }

  /** Prose wrapped near WIDTH columns, as plain lines. */
  function wrap(text, indent) {
    return comment(text, WIDTH - (indent || 0)).map((l) => " ".repeat(indent || 0) + l.slice(2));
  }

  /** "set" to write the key, "comment" to show its default, or null to leave it out. */
  function emitted(def, v, a) {
    if (def.deprecated) return null;
    if (def.required) return "set";
    if (def.type === "edges") return Object.keys(v[def.key]).length ? "set" : a.everyKey ? "comment" : null;
    if (!active(def, v, a)) return a.everyKey ? "comment" : null;
    if (!same(v[def.key], def.default)) return "set";
    return a.everyKey ? "comment" : null;
  }

  function renderToml(schema, a, v) {
    const host = hostOf(a);
    const out = [];
    const extra = {};
    if (a.target === "systemd") {
      extra.cert_path = "The unit hands it to the relay with LoadCredential.";
      extra.key_path = extra.cert_path;
    } else if (a.target === "docker") {
      extra.cert_path = "In /srv/voipc, which the container sees as /data.";
      extra.key_path = extra.cert_path;
    }
    const tables = [];
    const byTable = new Map();
    for (const d of schema.keys) {
      if (d.file !== "toml") continue;
      const dot = d.key.lastIndexOf(".");
      const table = dot < 0 ? "" : d.key.slice(0, dot);
      if (!byTable.has(table)) {
        byTable.set(table, []);
        tables.push(table);
      }
      byTable.get(table).push(d);
    }
    // Top-level keys first: TOML puts every key after a [table] header into that table
    tables.sort((x, y) => (x === "" ? -1 : y === "" ? 1 : 0));

    const entry = (d, how) => {
      const lines = comment(d.help + (extra[d.key] ? " " + extra[d.key] : ""));
      const leaf = d.key.split(".").pop();
      const x = v[d.key];
      if (how === "set") lines.push(leaf + " = " + tomlValue(x));
      else if (d.default === null) lines.push("# " + leaf + ": unset by default");
      else lines.push("# " + leaf + " = " + tomlValue(d.default));
      return lines.join("\n");
    };

    for (const table of tables) {
      const entries = [];
      let edges = null;
      for (const d of byTable.get(table)) {
        const how = emitted(d, v, a);
        if (!how) continue;
        if (d.type === "edges") {
          edges = how;
          continue;
        }
        entries.push(entry(d, how));
      }
      if (entries.length) out.push((table ? "[" + table + "]\n\n" : "") + entries.join("\n\n"));
      if (edges) {
        // [pool.edges] stands on its own: TOML needs no [pool] above it
        const d = defs(schema).get("pool.edges");
        const names = Object.keys(v["pool.edges"]);
        const lines = comment(d.help);
        lines.push("[pool.edges]");
        if (names.length) for (const n of names) lines.push(tomlKey(n) + " = " + tomlString(GENERATE));
        else lines.push('# fra1 = "a secret of 32 characters or more, as in that edge\'s edge.toml"');
        out.push(lines.join("\n"));
      }
    }

    const head = ["# server.toml for " + host, "# Made at " + SITE].concat(
      comment(
        a.everyKey
          ? "Every key: the ones left at their default are commented out."
          : "Only what differs from the defaults is here; the page's reference lists every key."
      )
    );
    const body = out.join("\n\n") + "\n";
    if (body.indexOf(GENERATE) >= 0) {
      head.push(
        ...comment(
          GENERATE + " marks a secret. setup.sh replaces each with its own `openssl rand -hex 32`; by hand, do the same. The relay refuses to start while one is left."
        )
      );
    }
    return head.join("\n") + "\n\n" + body;
  }

  function renderSettings(schema, a, v) {
    const obj = {};
    let any = false;
    for (const d of schema.keys) {
      if (d.file !== "settings") continue;
      const differs = !same(v[d.key], d.default);
      if (differs || a.everyKey) obj[d.key] = v[d.key];
      if (differs) any = true;
    }
    return any || a.everyKey ? JSON.stringify(obj, null, 2) + "\n" : null;
  }

  function redirectBase(a, v) {
    return v["accounts.public_url"] || "https://" + hostPort(hostOf(a), v.tcp_port);
  }

  function renderEnv(schema, a, v) {
    const chosen = schema.providers.filter((p) => (a.providers || []).indexOf(p.id) >= 0);
    if (v["accounts.mode"] === "off" || !chosen.length) return null;
    const lines = comment(
      "Sign-in with a provider (docs/ACCOUNTS.md). Make an application at each provider for this server, " +
        "with the redirect address below, put its id and secret here, take the # off both lines, " +
        "and restart the relay. Keep this file to root."
    );
    for (const p of chosen) {
      lines.push("", "# " + p.label + ": " + redirectBase(a, v) + "/account/oauth/" + p.id + "/cb");
      lines.push("# " + p.env + "_ID=", "# " + p.env + "_SECRET=");
    }
    return lines.join("\n") + "\n";
  }

  function renderUnit(a, v, where, env) {
    return [
      "[Unit]",
      "Description=VoIPC relay",
      "After=network-online.target",
      "Wants=network-online.target",
      "",
      "[Service]",
      "User=voipc",
      "Group=voipc",
      "ExecStart=" + where.bin + " \\",
      "  --config /etc/voipc/server.toml \\",
      "  --cert ${CREDENTIALS_DIRECTORY}/cert.pem \\",
      "  --key ${CREDENTIALS_DIRECTORY}/key.pem",
      "LoadCredential=cert.pem:" + v.cert_path,
      "LoadCredential=key.pem:" + v.key_path,
    ]
      .concat(env ? ["EnvironmentFile=" + where.env] : [])
      .concat([
        "StateDirectory=voipc",
        "WorkingDirectory=/var/lib/voipc",
        "UMask=0077",
        "Restart=on-failure",
        "NoNewPrivileges=yes",
        "CapabilityBoundingSet=",
        "ProtectSystem=strict",
        "ProtectHome=yes",
        "PrivateTmp=yes",
        "PrivateDevices=yes",
        "ProtectKernelTunables=yes",
        "ProtectKernelModules=yes",
        "ProtectKernelLogs=yes",
        "ProtectControlGroups=yes",
        "ProtectClock=yes",
        "ProtectHostname=yes",
        "ProtectProc=invisible",
        "ProcSubset=pid",
        "RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX",
        "RestrictNamespaces=yes",
        "RestrictRealtime=yes",
        "RestrictSUIDSGID=yes",
        "LockPersonality=yes",
        "MemoryDenyWriteExecute=yes",
        "SystemCallArchitectures=native",
        "SystemCallFilter=@system-service",
        "LimitNOFILE=65536",
        "",
        "[Install]",
        "WantedBy=multi-user.target",
        "",
      ])
      .join("\n");
  }

  // ── The setup script ─────────────────────────────────────────────────

  function sq(s) {
    return "'" + String(s).replace(/'/g, "'\\''") + "'";
  }

  function heredoc(path, text) {
    return "cat > " + path + " <<'VOIPC_EOF'\n" + text + "VOIPC_EOF";
  }

  const FILL = [
    ...comment("Each " + GENERATE + " becomes a secret of its own, made here: none was ever on the web page."),
    "fill_secrets() {",
    "  awk 'BEGIN { c = \"openssl rand -hex 32\" }",
    "    { while ((i = index($0, \"" + GENERATE + "\")) > 0) {",
    "        if ((c | getline s) <= 0) exit 1",
    "        close(c)",
    "        $0 = substr($0, 1, i - 1) s substr($0, i + " + GENERATE.length + ")",
    "    } print }' \"$1\" > \"$1.new\" && mv \"$1.new\" \"$1\"",
    "}",
  ].join("\n");

  function selfSigned(host, kind, keyOut, certOut) {
    const san = kind === "ipv4" || kind === "ipv6" ? "IP:" + host : "DNS:" + host;
    return [
      "openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \\",
      "  -keyout " + keyOut + " -out " + certOut + " \\",
      '  -days 365 -nodes -subj "/CN=voipc" \\',
      '  -addext "subjectAltName=' + san + '"',
    ].join("\n");
  }

  /** Whether the container shares the server's network. With `-p`, everyone who comes over IPv6 reaches
      the relay as one address. The image's user may open no port below 1024 there, so those keep `-p`. */
  function hostNetwork(v) {
    return v.tcp_port >= 1024 && v.udp_port >= 1024;
  }

  /** Prose the script prints from inside an `if`, wrapped as its comments are. */
  function echoes(text) {
    return wrap(text, 10).map((l) => '  echo "' + l.trim() + '"');
  }

  /** What the script says once `health` passed, which asks over TCP. */
  function answersOnTcp(v) {
    return [
      '  echo "The relay answers on port ' + v.tcp_port + '."',
      ...echoes("This checked TCP only. Join once from another network. If the page loads and joining fails, UDP port " + v.udp_port + " is closed at your provider."),
    ];
  }

  /** Fedora and RHEL relatives install certbot with its timer off, so nothing would renew. */
  function renewalTimer() {
    return [
      ...comment("Some packages leave certbot's renewal timer off: this turns it on."),
      "timer=",
      "for t in certbot-renew.timer certbot.timer \\",
      "  snap.certbot.renew.timer; do",
      '  if systemctl enable --now "$t" 2>/dev/null; then timer=$t; break; fi',
      "done",
      'if [ -z "$timer" ]; then',
      ...echoes("No renewal timer found. Run certbot renew twice a day from cron, or the certificate ends in 90 days."),
      "fi",
    ];
  }

  function firewall(v, a, root) {
    const t = v.tcp_port;
    const u = v.udp_port;
    const le = a.cert === "letsencrypt";
    if (!root) {
      return [
        "# The relay needs TCP " + t + " and UDP " + u + " open. With a firewall here:",
        "#   sudo ufw allow " + t + "/tcp && sudo ufw allow " + u + "/udp",
        "#   sudo firewall-cmd --permanent --add-port=" + t + "/tcp",
        "#   sudo firewall-cmd --permanent --add-port=" + u + "/udp",
        "#   sudo firewall-cmd --reload",
      ].join("\n");
    }
    const lines = [];
    const ufw = (ports) => ["if command -v ufw >/dev/null; then"].concat(ports.map((p) => "  ufw allow " + p), ["fi"]);
    const fwd = (ports) =>
      ["if firewall-cmd --state >/dev/null 2>&1; then"].concat(
        ports.map((p) => "  firewall-cmd --permanent " + p),
        ["  firewall-cmd --reload", "fi"]
      );
    if (a.target === "docker" && !hostNetwork(v)) {
      lines.push("# Docker opens the ports it publishes itself, past ufw and firewalld.");
      if (le) lines.push(...ufw(["80/tcp"]), ...fwd(["--add-port=80/tcp"]));
    } else {
      lines.push(...ufw([t + "/tcp", u + "/udp"].concat(le ? ["80/tcp"] : [])));
      lines.push(...fwd(["--add-port=" + t + "/tcp --add-port=" + u + "/udp"].concat(le ? ["--add-port=80/tcp"] : [])));
    }
    lines.push(...comment("A cloud provider's firewall (a security group) is set in its console: open the same ports there."));
    return lines.join("\n");
  }

  function presetLine(a) {
    return a.preset === "none" ? null : a.preset;
  }

  /** The start every script shares: what it is, then the checks that it can run here. */
  function preamble(what, run, guard, need, root) {
    const lines = ["#!/bin/sh"].concat(comment(what), [
      "# Made at " + SITE,
      run,
      "# It stops at the first step that fails.",
      "set -eu",
      "umask 077",
      "say() { printf '\\n== %s\\n' \"$*\"; }",
      "",
    ]);
    if (root) lines.push('[ "$(id -u)" = 0 ] || { echo "Run it as root: sudo sh setup.sh"; exit 1; }');
    lines.push("if [ -e " + guard + " ]; then");
    if (root) {
      lines.push(
        ...echoes(
          guard + " exists. If an earlier run of this script stopped before its end, delete that file and run it again: it makes new secrets. If a relay already runs from it, leave it."
        )
      );
    } else {
      lines.push('  echo "' + guard + ' is here already: run this in an empty folder."');
    }
    lines.push(
      "  exit 1",
      "fi",
      "for tool in " + need.join(" ") + "; do",
      '  command -v "$tool" >/dev/null && continue',
      '  echo "This needs $tool: install it first."',
      "  exit 1",
      "done",
      "",
      FILL,
      ""
    );
    return lines;
  }

  function download(version) {
    return [
      "base=" + REPO + "/releases/download/v" + version,
      'curl -fLO "$base/voipc-server-linux-x86_64"',
      'curl -fLO "$base/SHA256SUMS"',
      "sha256sum -c SHA256SUMS --ignore-missing",
    ];
  }

  function readable(cert, key) {
    return ["for f in " + sq(cert) + " " + sq(key) + "; do", '  [ -r "$f" ] || { echo "Missing or unreadable: $f"; exit 1; }', "done"];
  }

  function writeFiles(out, where, files, owner) {
    out.push('say "3. The configuration, as the page showed it"', heredoc(where.toml, files.toml));
    const filled = [where.toml];
    if (files.settings) {
      out.push(heredoc(where.settings, files.settings));
      filled.push(where.settings);
    }
    if (files.env) out.push(heredoc(where.env, files.env));
    for (const f of filled) out.push("fill_secrets " + f);
    if (owner) for (const f of filled) out.push("chown " + owner + " " + f);
  }

  function scriptSystemd(c) {
    const { a, v, host, kind, where, files, version } = c;
    const le = a.cert === "letsencrypt";
    const need = ["curl", "openssl", "sha256sum", "systemctl", "awk"].concat(le ? ["certbot"] : []);
    const out = preamble("VoIPC relay on " + host + ": a systemd service.", "# Run it once, as root, on the server: sh setup.sh", "/etc/voipc/server.toml", need, true);
    out.push(
      'say "1. A user and directories for the relay"',
      "if ! id -u voipc >/dev/null 2>&1; then",
      "  useradd --system --home /var/lib/voipc --shell /usr/sbin/nologin voipc",
      "fi",
      "install -d -m 0755 /etc/voipc",
      "install -d -o voipc -g voipc -m 0700 /var/lib/voipc",
      "",
      'say "2. The relay: download, check, install"',
      'cd "$(mktemp -d)"',
      ...download(version),
      "# With the GitHub CLI, also check where it was built:",
      "# gh attestation verify voipc-server-linux-x86_64 --repo luki4fun/voipc"
    );
    if (v["update.enabled"]) {
      out.push(
        ...comment("Self-update replaces the binary, so it lives where the relay's user may write (OPERATING.md section 14)."),
        "install -d -o voipc -g voipc -m 0700 /var/lib/voipc/bin",
        "install -o voipc -g voipc -m 0755 voipc-server-linux-x86_64 \\",
        "  /var/lib/voipc/bin/voipc-server",
        "ln -sf /var/lib/voipc/bin/voipc-server /usr/local/bin/voipc-server",
        ...comment("SELinux (Fedora, RHEL and relatives) lets systemd start no program from there without this. A version the relay fetches takes the label of its directory."),
        'if [ "$(getenforce 2>/dev/null || echo Disabled)" != Disabled ]; then',
        "  if command -v semanage >/dev/null; then",
        "    files='/var/lib/voipc/bin(/.*)?'",
        '    semanage fcontext -a -t bin_t "$files" 2>/dev/null ||',
        '      semanage fcontext -m -t bin_t "$files"',
        "    restorecon -R /var/lib/voipc/bin",
        "  else",
        "    chcon -R -t bin_t /var/lib/voipc/bin",
        "  fi",
        "fi"
      );
    } else {
      out.push("install -m 0755 voipc-server-linux-x86_64 /usr/local/bin/voipc-server");
    }
    out.push("cd /", "");
    writeFiles(out, where, files, "voipc:voipc");
    out.push("", 'say "4. The firewall"', firewall(v, a, true));
    out.push("", 'say "5. The certificate"');
    if (le) {
      out.push(
        ...comment(
          "Port 80 must be free for a moment; with a web server on it, use `certbot certonly --webroot` instead. certbot renews the certificate by itself, and the hook restarts the relay, which drops calls in progress."
        ),
        "certbot certonly --standalone -d " + host + " \\",
        "  --deploy-hook 'systemctl try-restart voipc.service || true'",
        ...renewalTimer()
      );
    } else if (a.cert === "selfsigned") {
      out.push(selfSigned(host, kind, where.key, where.cert));
    } else {
      out.push(...comment("Your own certificate: systemd reads both files as root and hands them to the relay."), ...readable(v.cert_path, v.key_path));
    }
    const preset = presetLine(a);
    if (preset) {
      out.push(
        "",
        'say "6. Channels: the ' + preset + ' preset"',
        ...comment(
          "Locked channels get passwords, printed once below: note them. It leaves server_settings.json as written above, which already holds what the preset needs."
        ),
        "cd /var/lib/voipc",
        "if [ ! -e channels.json ]; then",
        "  runuser -u voipc -- voipc-server channels init " + preset,
        "fi",
        "cd /"
      );
    }
    out.push(
      "",
      'say "7. The service"',
      heredoc("/etc/systemd/system/voipc.service", files.unit),
      "systemctl daemon-reload",
      "systemctl enable --now voipc",
      "",
      'say "8. Checks"',
      "sleep 3",
      "if voipc-server -c /etc/voipc/server.toml health; then",
      ...answersOnTcp(v),
      "else",
      '  echo "It does not answer yet: journalctl -u voipc -e says why."',
      '  echo "What follows holds once it does."',
      "fi"
    );
    if (a.cert === "selfsigned") {
      out.push('echo "Its fingerprint, for your users to compare at first connect:"', "voipc-server -c /etc/voipc/server.toml cert fingerprint");
    }
    out.push(
      "",
      ending(c, {
        token: "sudo grep admin_token /etc/voipc/server.toml",
        log: "journalctl -u voipc",
        game: "sudo grep game_token " + where.settings,
        edges: "sudo grep -A64 pool.edges /etc/voipc/server.toml",
        invite: ["sudo runuser -u voipc -- \\", "  voipc-server -c /etc/voipc/server.toml admin invite"],
        backup: "/var/lib/voipc",
        restart: "sudo systemctl restart voipc",
      })
    );
    return out.join("\n") + "\n";
  }

  function scriptDocker(c) {
    const { a, v, host, kind, where, files, version } = c;
    const le = a.cert === "letsencrypt";
    const need = ["docker", "openssl", "awk"].concat(le ? ["certbot"] : []);
    const out = preamble("VoIPC relay on " + host + ": a Docker container.", "# Run it once, as root, on the server: sh setup.sh", "/srv/voipc/server.toml", need, true);
    out.push(
      'say "1. The image"',
      "image=" + IMAGE + ":" + version,
      'docker pull "$image"',
      "",
      'say "2. Its directory: /srv/voipc, which the container sees as /data"',
      ...comment("`:Z`, below, is for SELinux (Fedora, RHEL and relatives): without that label the container may not read it."),
      "install -d -o 65532 -g 65532 -m 0700 /srv/voipc"
    );
    if (files.env || le) out.push("install -d -m 0755 /etc/voipc");
    out.push("");
    writeFiles(out, where, files, "65532:65532");
    out.push("", 'say "4. The firewall"', firewall(v, a, true));
    out.push("", 'say "5. The certificate"');
    if (le) {
      out.push(
        ...comment("The container reads the certificate at start only: after each renewal, this hook copies it in and restarts the container."),
        heredoc(
          "/etc/voipc/cert-hook.sh",
          [
            "#!/bin/sh",
            "src=/etc/letsencrypt/live/" + host,
            "cd /srv/voipc",
            'install -o 65532 -g 65532 -m 0600 "$src/fullchain.pem" cert.pem',
            'install -o 65532 -g 65532 -m 0600 "$src/privkey.pem" key.pem',
            "docker restart voipc >/dev/null 2>&1 || true",
            "",
          ].join("\n")
        ),
        "chmod 0700 /etc/voipc/cert-hook.sh",
        ...comment("Port 80 must be free for a moment; with a web server on it, use `certbot certonly --webroot` instead."),
        "certbot certonly --standalone -d " + host + " \\",
        "  --deploy-hook /etc/voipc/cert-hook.sh",
        ...renewalTimer(),
        "/etc/voipc/cert-hook.sh"
      );
    } else if (a.cert === "selfsigned") {
      out.push(selfSigned(host, kind, "/srv/voipc/key.pem", "/srv/voipc/cert.pem"), "chown 65532:65532 /srv/voipc/key.pem /srv/voipc/cert.pem");
    } else {
      out.push(
        "cd /srv/voipc",
        "install -o 65532 -g 65532 -m 0600 " + sq(a.ownCert.trim()) + " cert.pem",
        "install -o 65532 -g 65532 -m 0600 " + sq(a.ownKey.trim()) + " key.pem",
        "cd /",
        "# Renewed? Copy both in again the same way, then: docker restart voipc"
      );
    }
    const preset = presetLine(a);
    if (preset) {
      out.push(
        "",
        'say "6. Channels: the ' + preset + ' preset"',
        ...comment(
          "Locked channels get passwords, printed once below: note them. It leaves server_settings.json as written above, which already holds what the preset needs."
        ),
        "if [ ! -e /srv/voipc/channels.json ]; then",
        '  docker run --rm -v /srv/voipc:/data:Z "$image" channels init ' + preset,
        "fi"
      );
    }
    out.push("", 'say "7. Start it"');
    if (hostNetwork(v)) {
      out.push(...comment("On the server's own network: through `-p`, everyone who comes over IPv6 would reach the relay as one address, with one limit and one ban for all of them."));
    } else {
      out.push(
        ...comment(
          "Published ports, as the container's user may not open one below 1024 on the server's own network. People who come over IPv6 then all count as one address, unless the container is on a network made with `docker network create --ipv6` (Docker 27 or newer)."
        )
      );
    }
    out.push(
      "docker run -d --name voipc --restart unless-stopped \\",
      "  -v /srv/voipc:/data:Z \\",
      hostNetwork(v) ? "  --network host \\" : "  -p " + v.tcp_port + ":" + v.tcp_port + "/tcp -p " + v.udp_port + ":" + v.udp_port + "/udp \\"
    );
    if (files.env) out.push("  --env-file " + where.env + " \\");
    out.push(
      '  "$image"',
      "",
      'say "8. Checks"',
      "sleep 3",
      "if docker exec voipc /voipc-server -c /data/server.toml health; then",
      ...answersOnTcp(v),
      "else",
      '  echo "It does not answer yet: docker logs voipc says why."',
      '  echo "What follows holds once it does."',
      "fi"
    );
    if (a.cert === "selfsigned") {
      out.push('echo "Its fingerprint, for your users to compare at first connect:"', "docker exec voipc /voipc-server -c /data/server.toml cert fingerprint");
    }
    out.push(
      "",
      ending(c, {
        token: "sudo grep admin_token /srv/voipc/server.toml",
        log: "docker logs voipc",
        game: "sudo grep game_token /srv/voipc/server_settings.json",
        edges: "sudo grep -A64 pool.edges /srv/voipc/server.toml",
        invite: "docker exec voipc /voipc-server -c /data/server.toml admin invite",
        backup: "/srv/voipc",
        restart: "docker restart voipc",
      })
    );
    return out.join("\n") + "\n";
  }

  function scriptFolder(c) {
    const { a, v, host, kind, files, version } = c;
    const own = a.cert === "own";
    const out = preamble(
      "VoIPC relay on " + host + ", to try it: in this folder, in the foreground. Ctrl+C stops it.",
      "# Run it in an empty folder, as yourself: sh setup.sh",
      "server.toml",
      ["curl", "openssl", "sha256sum", "awk"],
      false
    );
    out.push('say "1. The relay: download and check"', ...download(version), "chmod 0755 voipc-server-linux-x86_64", "");
    writeFiles(out, { toml: "server.toml", settings: "server_settings.json", env: "voipc.env" }, files, null);
    out.push("", 'say "4. The certificate"');
    if (own) out.push(...readable(v.cert_path, v.key_path));
    else out.push("mkdir -p certs", selfSigned(host, kind, "certs/server.key", "certs/server.crt"));
    const preset = presetLine(a);
    if (preset) {
      out.push(
        "",
        'say "5. Channels: the ' + preset + ' preset"',
        "# Locked channels get passwords, printed once below: note them.",
        "if [ ! -e channels.json ]; then",
        "  ./voipc-server-linux-x86_64 channels init " + preset,
        "fi"
      );
    }
    out.push("", 'say "6. The firewall"', firewall(v, a, false), "", 'say "7. Start"');
    if (!own) {
      out.push('echo "Its fingerprint, for your users to compare at first connect:"', "./voipc-server-linux-x86_64 -c server.toml cert fingerprint");
    }
    out.push(
      ending(c, {
        token: "grep admin_token server.toml",
        log: "the lines below",
        game: "grep game_token server_settings.json",
        edges: "grep -A64 pool.edges server.toml",
        invite: "./voipc-server-linux-x86_64 -c server.toml admin invite",
        backup: "this folder",
        restart: "Ctrl+C, then this script's last line again",
      })
    );
    if (files.env) out.push("set -a", ". ./voipc.env", "set +a");
    out.push("exec ./voipc-server-linux-x86_64 -c server.toml");
    return out.join("\n") + "\n";
  }

  /** What to do next, said once the relay is up: each command on a line of its own. Secrets stay in their files. */
  function ending(c, how) {
    const { a, v, host, files } = c;
    const out = [""];
    const say = (text, cmd) => {
      out.push(...wrap(text));
      if (cmd) for (const l of [].concat(cmd)) out.push("  " + l);
    };
    say("People join at https://" + hostPort(host, v.tcp_port) + "/ in a browser, or with " + hostPort(host, v.udp_port) + " in the app.");
    if (a.cert === "selfsigned") say("With a self-signed certificate the browser warns once; the apps pin it at first connect.");
    if (v.admin_token === GENERATE) say("Admin token:", how.token);
    else say("Admin token: a new one in the log at every start (" + how.log + ").");
    if (v["accounts.mode"] !== "off") {
      if (v["accounts.registration"] !== "open") say("Sign-up needs a code:", how.invite);
      say("Sign up, then enter the admin token in the app: your account becomes the first admin.");
      if (/^sqlite:/.test(v["accounts.database"])) {
        say("Back up the database and voipc-accounts.key together, from " + how.backup + " (docs/OPERATING.md section 7).");
      }
    }
    if (v.game_token === GENERATE) say("Game token, for the game server's VoIPC settings:", how.game);
    if (Object.keys(v["pool.edges"]).length) say("Edge secrets, for each edge's edge.toml:", how.edges);
    if (files.env) say("Provider sign-in: fill in the ids and secrets in " + c.where.env + ", then " + how.restart + ".");
    out.push("");
    return heredocEcho(out);
  }

  function heredocEcho(lines) {
    return "cat <<'VOIPC_EOF'\n" + lines.join("\n") + "\nVOIPC_EOF";
  }

  // ── The whole of it ──────────────────────────────────────────────────

  /**
   * Everything the page shows for these answers.
   * @returns {{ files: {id:string,name:string,path:string,text:string}[], errors: object[], warnings: object[] }}
   */
  function build(schema, a, opts) {
    const version = (opts && opts.version) || "VERSION";
    const { errors, warnings } = check(schema, a);
    const v = effective(schema, a);
    const where = layout(a);
    const host = hostOf(a);
    const kind = addressKind(a.address).kind;
    const files = {
      toml: renderToml(schema, a, v),
      settings: renderSettings(schema, a, v),
      env: renderEnv(schema, a, v),
    };
    if (a.target === "systemd") files.unit = renderUnit(a, v, where, !!files.env);
    const c = { a, v, host, kind, where, files, version };
    const script = a.target === "docker" ? scriptDocker(c) : a.target === "folder" ? scriptFolder(c) : scriptSystemd(c);
    const list = [{ id: "script", name: "setup.sh", path: "setup.sh", text: script }];
    list.push({ id: "toml", name: "server.toml", path: where.toml, text: files.toml });
    if (files.settings) list.push({ id: "settings", name: "server_settings.json", path: where.settings, text: files.settings });
    if (files.unit) list.push({ id: "unit", name: "voipc.service", path: "/etc/systemd/system/voipc.service", text: files.unit });
    if (files.env) list.push({ id: "env", name: "voipc.env", path: where.env, text: files.env });
    return { files: list, errors, warnings, values: v };
  }

  return {
    GENERATE,
    start,
    effective,
    active,
    check,
    build,
    addressKind,
    nested,
    tomlString,
    defs,
  };
});
