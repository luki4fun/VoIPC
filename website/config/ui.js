// The setup page: answers from the form into generate.js, its files into the console.
//
// Nothing is stored and nothing is sent: the answers live in this page until it
// closes. Keys, defaults and limits come from the schema embedded in the page
// (#config-schema, written by `npm run site:config` from config/schema.json).
(function () {
  "use strict";
  const root = document.documentElement;
  root.classList.add("js");
  const G = window.VoipcConfig;
  const schemaEl = document.getElementById("config-schema");
  if (!G || !schemaEl) return;
  const schema = JSON.parse(schemaEl.textContent);
  const version = root.dataset.version;
  const $ = (id) => document.getElementById(id);
  const byKey = G.defs(schema);
  const GENERATE = G.GENERATE;

  const a = G.start();
  const baseline = G.start().values;
  const touched = new Set();
  let mode = "quick";
  let fileId = "script";
  let last = null;
  const shown = {}; // file id -> the text the console last showed, to light what changed

  const QUICK_KEYS = ["server_name", "accounts.mode", "admin_token"];
  const FIELD_OF = {
    address: "q-address",
    ownCert: "q-own-cert",
    ownKey: "q-own-key",
    server_name: "q-name",
    preset: "q-preset",
  };
  const ROW_OF = { target: "target", cert: "cert", ownCert: "cert", ownKey: "cert", "accounts.mode": "accounts" };

  // ── Words that depend on an answer ─────────────────────────────────

  // One line each: the rest is in the reference and in the files' own comments
  const TARGET_HELP = {
    systemd: "Starts at boot and again after a crash.",
    docker: "One directory, /srv/voipc, seen as /data.",
    folder: "Runs as you, in the foreground; to try it.",
  };
  const CERT_HELP = {
    letsencrypt: "Needs a domain and port 80; renews by itself.",
    selfsigned: "Browsers warn once; the apps pin it.",
    own: "PEM files already on the server.",
  };
  const ACCOUNTS_HELP = {
    off: "No database: nothing kept past a restart.",
    optional: "Names and kept messages in SQLite; guests welcome.",
    required: "As optional, and guests are refused.",
  };
  const HEAD_NOTE = {
    quick: "Six answers; the relay's files appear beside them.",
    advanced: "Every other key, by the table it lives in; address, certificate and channels stay in Quick.",
    reference: "Every key, its default and what the relay takes.",
  };
  const RUN_NOTE = {
    systemd: "On the server, as root: <code>sudo sh setup.sh</code>. It stops at the first step that fails.",
    docker: "On the server, as root, with Docker installed: <code>sudo sh setup.sh</code>.",
    folder: "In an empty folder, as yourself: <code>sh setup.sh</code>. Ctrl+C stops the relay.",
  };

  // ── Quick ───────────────────────────────────────────────────────────

  function fillPresets() {
    const sel = $("q-preset");
    // The name alone: the line under the field carries the summary
    for (const p of schema.presets) sel.add(new Option(p.label.split(" — ")[0], p.id));
    sel.add(new Option("None: no rooms that stay", "none"));
  }

  function bindQuick() {
    $("q-address").addEventListener("input", (e) => set(() => (a.address = e.target.value)));
    $("q-address").addEventListener("blur", () => touch("address"));
    $("q-own-cert").addEventListener("input", (e) => set(() => (a.ownCert = e.target.value)));
    $("q-own-cert").addEventListener("blur", () => touch("ownCert"));
    $("q-own-key").addEventListener("input", (e) => set(() => (a.ownKey = e.target.value)));
    $("q-own-key").addEventListener("blur", () => touch("ownKey"));
    $("q-name").addEventListener("input", (e) => set(() => (a.values.server_name = e.target.value.trim() ? e.target.value : null)));
    $("q-preset").addEventListener("change", (e) => set(() => (a.preset = e.target.value)));
    radios("target", (v) => (a.target = v));
    radios("cert", (v) => (a.cert = v));
    radios("accounts", (v) => (a.values["accounts.mode"] = v));
  }

  function radios(name, apply) {
    for (const input of document.querySelectorAll('input[name="' + name + '"]')) {
      input.addEventListener("change", () => {
        if (input.checked) set(() => apply(input.value));
      });
    }
  }

  function setRadio(name, value) {
    for (const input of document.querySelectorAll('input[name="' + name + '"]')) {
      input.checked = input.value === value;
      input.parentElement.classList.toggle("on", input.checked);
    }
  }

  function syncQuick(v) {
    if (document.activeElement !== $("q-address")) $("q-address").value = a.address;
    if (document.activeElement !== $("q-name")) $("q-name").value = v.server_name || "";
    $("q-own-cert").value = a.ownCert;
    $("q-own-key").value = a.ownKey;
    $("q-preset").value = a.preset;
    setRadio("target", a.target);
    setRadio("cert", a.cert);
    setRadio("accounts", v["accounts.mode"]);
    $("own-paths").hidden = a.cert !== "own";
    $("h-target").textContent = TARGET_HELP[a.target];
    $("h-cert").textContent = CERT_HELP[a.cert];
    $("h-accounts").textContent = ACCOUNTS_HELP[v["accounts.mode"]];
    const p = schema.presets.find((x) => x.id === a.preset);
    $("h-preset").textContent = p ? p.summary : "Only the rooms people make while they are there.";
  }

  /** What Quick does not ask, as it stands: each opens its key in Advanced. */
  function renderDefaults(v) {
    const box = $("defaults");
    // The keys themselves, as the file will say them
    const items = ["tcp_port", "admin_token", "tcp_fallback", "files.enabled", "update.enabled"].map((key) => [
      key,
      key + " = " + (v[key] === null ? "unset" : typeof v[key] === "string" ? JSON.stringify(v[key]) : String(v[key])),
    ]);
    const quick = new Set(QUICK_KEYS.concat(items.map((i) => i[0])));
    const more = schema.keys.filter((d) => !quick.has(d.key) && d.key in a.values && JSON.stringify(a.values[d.key]) !== JSON.stringify(d.default)).length + (a.edges.length ? 1 : 0);
    box.textContent = "";
    const p = document.createElement("p");
    p.textContent = "Not asked here; each opens in Advanced" + (more ? ", where " + more + " more are set" : "") + ":";
    const ul = document.createElement("ul");
    for (const [key, text] of items) {
      const li = document.createElement("li");
      const b = document.createElement("button");
      b.type = "button";
      b.className = "chip";
      b.textContent = text;
      b.addEventListener("click", () => openKey(key));
      li.append(b);
      ul.append(li);
    }
    box.append(p, ul);
  }

  // ── Advanced ────────────────────────────────────────────────────────

  const adv = {}; // key -> { row, input, count }

  function idOf(key) {
    return "a-" + key.replace(/[^a-z0-9_]/gi, "-");
  }

  function control(d) {
    const id = idOf(d.key);
    if (d.key === "cert_path" || d.key === "key_path") {
      const out = document.createElement("output");
      out.id = id;
      return out;
    }
    if (d.type === "bool") {
      const label = document.createElement("label");
      label.className = "check";
      const input = document.createElement("input");
      input.type = "checkbox";
      input.id = id;
      input.addEventListener("change", () => set(() => (a.values[d.key] = input.checked)));
      label.append(input, document.createTextNode("on"));
      label.input = input;
      return label;
    }
    if (d.type === "enum" || d.type === "secret") {
      const sel = document.createElement("select");
      sel.className = "field";
      sel.id = id;
      const opts =
        d.type === "enum"
          ? d.values.map((x) => [x, x])
          : d.key === "admin_token"
            ? [[GENERATE, "Made by setup.sh on the server, kept in server.toml"], ["", "Unset: a new one in the log at every start"]]
            : [["", "None"], [GENERATE, "Made by setup.sh on the server"]];
      for (const [value, text] of opts) sel.add(new Option(text, value));
      sel.addEventListener("change", () =>
        set(() => (a.values[d.key] = d.type === "secret" && sel.value === "" ? null : sel.value))
      );
      return sel;
    }
    if (d.type === "edges") return edgesControl(d);
    const input = document.createElement("input");
    input.className = "field" + (d.type === "string" && d.file === "settings" ? " prose" : "");
    input.id = id;
    input.autocomplete = "off";
    input.spellcheck = false;
    if (d.type === "int") {
      input.type = "number";
      input.inputMode = "numeric";
      if (d.min !== undefined) input.min = String(d.min);
      if (d.max !== undefined) input.max = String(d.max);
      input.addEventListener("input", () => {
        const raw = input.value.trim();
        set(() => (a.values[d.key] = /^\d+$/.test(raw) ? Number(raw) : raw));
      });
    } else {
      input.type = "text";
      if (d.default) input.placeholder = d.default;
      input.addEventListener("input", () =>
        set(() => (a.values[d.key] = input.value === "" && d.default === null ? null : input.value))
      );
    }
    return input;
  }

  function edgesControl(d) {
    const wrap = document.createElement("div");
    wrap.className = "ctl";
    const list = document.createElement("div");
    list.className = "edges";
    const add = document.createElement("div");
    add.className = "add";
    const input = document.createElement("input");
    input.className = "field";
    input.id = idOf(d.key);
    input.placeholder = "fra1";
    input.autocomplete = "off";
    input.spellcheck = false;
    input.setAttribute("aria-label", "Name of a new edge");
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "btn";
    btn.textContent = "Add edge";
    const addOne = () => {
      const name = input.value.trim();
      if (!name) return;
      input.value = "";
      set(() => a.edges.push(name));
    };
    btn.addEventListener("click", addOne);
    input.addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        addOne();
      }
    });
    add.append(input, btn);
    wrap.append(list, add);
    wrap.list = list;
    return wrap;
  }

  function renderEdges(box) {
    box.list.textContent = "";
    a.edges.forEach((name, i) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "chip";
      b.textContent = name;
      b.insertAdjacentHTML("beforeend", '<svg class="icon" aria-hidden="true"><use href="#i-x"/></svg>');
      b.setAttribute("aria-label", "Remove edge " + name);
      b.addEventListener("click", () => set(() => a.edges.splice(i, 1)));
      box.list.append(b);
    });
  }

  function providersRow() {
    const row = document.createElement("div");
    row.className = "key";
    row.dataset.when = "accounts";
    const k = document.createElement("div");
    k.className = "k";
    k.textContent = "VOIPC_OAUTH_*";
    const ctl = document.createElement("div");
    ctl.className = "ctl";
    for (const p of schema.providers) {
      const label = document.createElement("label");
      label.className = "check";
      const input = document.createElement("input");
      input.type = "checkbox";
      input.value = p.id;
      input.addEventListener("change", () =>
        set(() => (a.providers = input.checked ? a.providers.concat(p.id) : a.providers.filter((x) => x !== p.id)))
      );
      label.append(input, document.createTextNode(p.label));
      ctl.append(label);
    }
    const help = document.createElement("p");
    help.className = "help";
    help.textContent =
      "Sign-in with a provider, beside public_url. The files get a voipc.env with a line for each one's id and secret, for you to fill in on the server.";
    ctl.append(help);
    row.append(k, ctl);
    adv.providers = { row, inputs: ctl.querySelectorAll("input") };
    return row;
  }

  function buildAdvanced() {
    const box = $("advanced");
    for (const g of schema.groups) {
      const keys = schema.keys.filter((d) => d.group === g.id && !d.deprecated);
      const section = document.createElement("section");
      section.setAttribute("aria-labelledby", "g-" + g.id);
      const head = document.createElement("div");
      head.className = "group-head";
      const h = document.createElement("h3");
      h.id = "g-" + g.id;
      h.textContent = g.title;
      const file = document.createElement("span");
      file.textContent = g.file === "settings" ? "server_settings.json" : "server.toml";
      const count = document.createElement("span");
      count.className = "count";
      head.append(h, file, count);
      section.append(head);
      for (const d of keys) {
        const row = document.createElement("div");
        row.className = "key";
        const k = document.createElement("div");
        k.className = "k";
        const link = document.createElement("a");
        link.href = "#ref-" + d.key;
        link.textContent = d.key;
        link.title = "In the reference";
        k.append(link);
        const ctl = document.createElement("div");
        ctl.className = "ctl";
        const c = control(d);
        // The control itself, named by its key (edges carry their own name on the field inside)
        const named = c.tagName === "LABEL" ? c.input : c.tagName === "OUTPUT" || c.tagName === "DIV" ? null : c;
        if (named) named.setAttribute("aria-label", d.key);
        const help = document.createElement("p");
        help.className = "help";
        help.textContent = d.help;
        const def = document.createElement("p");
        def.className = "def";
        const msg = document.createElement("p");
        msg.className = "msg";
        msg.id = "m-" + d.key;
        msg.setAttribute("role", "alert");
        if (named) named.setAttribute("aria-describedby", msg.id);
        ctl.append(c, help, def, msg);
        row.append(k, ctl);
        section.append(row);
        adv[d.key] = { row, c, def, d };
        if (d.key === "accounts.mode") section.append(providersRow());
      }
      adv["group:" + g.id] = { count, keys };
      box.append(section);
    }
    $("every-key").addEventListener("change", (e) => set(() => (a.everyKey = e.target.checked)));
  }

  const WHEN_TEXT = {
    accounts: "Read only with accounts on.",
    files: "Read only while the file cache is on.",
    emotes: "Read only while emotes are on.",
    edges: "Read only while edges are set.",
  };

  function syncAdvanced(v) {
    for (const g of schema.groups) {
      const info = adv["group:" + g.id];
      const changed = info.keys.filter((d) => isChanged(d, v)).length;
      info.count.textContent = changed ? changed + " changed" : "";
    }
    for (const d of schema.keys) {
      const it = adv[d.key];
      if (!it) continue;
      const on = G.active(d, v, a);
      it.row.classList.toggle("changed", isChanged(d, v));
      it.row.classList.toggle("idle", !on);
      const x = v[d.key];
      const c = it.c;
      if (c.tagName === "OUTPUT") {
        c.textContent = x;
        it.def.textContent = "From Where it runs and Certificate, under Quick.";
        continue;
      }
      if (d.type === "edges") {
        renderEdges(c);
      } else if (c.tagName === "LABEL") {
        c.input.checked = !!x;
      } else if (document.activeElement !== c) {
        c.value = x === null ? "" : String(x);
      }
      const dflt = d.default === null ? "unset" : d.type === "edges" ? "none" : JSON.stringify(d.default);
      it.def.textContent = "Default " + dflt + "." + (on ? "" : " " + WHEN_TEXT[d.when]);
    }
    if (adv.providers) {
      adv.providers.row.classList.toggle("idle", v["accounts.mode"] === "off");
      for (const input of adv.providers.inputs) input.checked = a.providers.includes(input.value);
    }
    $("every-key").checked = a.everyKey;
  }

  function isChanged(d, v) {
    if (d.key === "cert_path" || d.key === "key_path" || d.deprecated) return false;
    if (d.type === "edges") return a.edges.length > 0;
    return JSON.stringify(v[d.key]) !== JSON.stringify(d.key in baseline ? baseline[d.key] : d.default);
  }

  // ── The files ───────────────────────────────────────────────────────

  function renderFiles(r) {
    const files = r.files;
    if (!files.some((f) => f.id === fileId)) fileId = "script";
    const tabs = $("files");
    tabs.textContent = "";
    for (const f of files) {
      const b = document.createElement("button");
      b.type = "button";
      b.setAttribute("role", "tab");
      b.id = "f-" + f.id;
      b.setAttribute("aria-controls", "console");
      b.setAttribute("aria-selected", String(f.id === fileId));
      b.tabIndex = f.id === fileId ? 0 : -1;
      b.textContent = f.name;
      b.addEventListener("click", () => {
        fileId = f.id;
        renderFiles(last);
      });
      b.addEventListener("keydown", (e) => tabKeys(e, tabs));
      tabs.append(b);
    }
    if (tabs.markEdges) tabs.markEdges();
    const f = files.find((x) => x.id === fileId);
    $("console").setAttribute("aria-labelledby", "f-" + f.id);
    const where = $("where");
    where.textContent = f.id === "script" ? "The whole setup, to run on the server" : "On the server: ";
    if (f.id !== "script") {
      const code = document.createElement("code");
      code.textContent = f.path;
      where.append(code);
    }
    $("download").querySelector("span").textContent = "Download " + f.name;
    showText(f);
  }

  let watcher = null;
  function showText(f) {
    const before = shown[f.id];
    shown[f.id] = f.text;
    const old = new Map();
    if (before !== undefined) for (const l of before.split("\n")) old.set(l, (old.get(l) || 0) + 1);
    const pre = $("text");
    pre.textContent = "";
    const lit = [];
    for (const line of f.text.replace(/\n$/, "").split("\n")) {
      const span = document.createElement("span");
      span.className = "ln" + (/^\s*#/.test(line) ? " cm" : "");
      span.textContent = line + "\n";
      if (before !== undefined) {
        const n = old.get(line) || 0;
        if (n) old.set(line, n - 1);
        else if (line.trim()) {
          span.classList.add("lit");
          lit.push(span);
        }
      }
      pre.append(span);
    }
    if (watcher) watcher.disconnect();
    if (!lit.length) return;
    const box = $("console");
    // The first changed line comes into view in the console, never by moving the page
    const top = lit[0].offsetTop;
    if (top < box.scrollTop || top > box.scrollTop + box.clientHeight - 40) {
      box.scrollTop = Math.max(0, top - box.clientHeight / 3);
    }
    // Lit until it has been on screen a moment, like a changed gate on a departures board
    if (!("IntersectionObserver" in window)) return;
    watcher = new IntersectionObserver(
      (entries) => {
        for (const e of entries) {
          if (!e.isIntersecting) continue;
          watcher.unobserve(e.target);
          setTimeout(() => e.target.classList.remove("lit"), 2400);
        }
      },
      { root: box, threshold: 1 }
    );
    for (const span of lit) watcher.observe(span);
  }

  function copy(text, button, idle) {
    const label = button.querySelector("span");
    const say = (t) => {
      label.textContent = t;
      setTimeout(() => (label.textContent = idle), 2400);
    };
    if (!navigator.clipboard) return say("Select and copy");
    navigator.clipboard.writeText(text).then(
      () => say("Copied"),
      () => say("Select and copy")
    );
  }

  function download(f) {
    const url = URL.createObjectURL(new Blob([f.text], { type: "text/plain" }));
    const link = document.createElement("a");
    link.href = url;
    link.download = f.name;
    document.body.append(link);
    link.click();
    link.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  // ── Problems ────────────────────────────────────────────────────────

  function label(key) {
    if (key === "address") return "Address";
    if (key === "target") return "Where it runs";
    if (key === "cert") return "Certificate";
    if (key === "ownCert") return "Certificate file";
    if (key === "ownKey") return "Key file";
    if (key === "preset") return "Channels";
    return key;
  }

  function renderProblems(r) {
    for (const el of document.querySelectorAll(".msg")) {
      el.textContent = "";
      el.classList.remove("err", "warn");
    }
    for (const el of document.querySelectorAll('[aria-invalid="true"]')) el.removeAttribute("aria-invalid");
    const show = (list, cls) => {
      for (const p of list) {
        // Quick's own fields speak once they have been left, or when the files are asked for
        if (cls === "err" && (p.key === "address" || p.key === "ownCert" || p.key === "ownKey") && !touched.has(p.key)) continue;
        const msg = $("m-" + p.key);
        if (msg && !msg.textContent) {
          msg.textContent = p.text;
          msg.classList.add(cls);
        }
        const field = $(FIELD_OF[p.key]) || (adv[p.key] && adv[p.key].c);
        if (cls === "err" && field && field.setAttribute && field.tagName !== "DIV") field.setAttribute("aria-invalid", "true");
      }
    };
    show(r.errors, "err");
    show(r.warnings, "warn");

    const box = $("problems");
    box.textContent = "";
    box.classList.remove("warn");
    const onlyAddress = r.errors.length === 1 && r.errors[0].key === "address" && !a.address.trim();
    if (onlyAddress) {
      const s = document.createElement("strong");
      s.textContent = "Type the address first";
      const p = document.createElement("p");
      p.textContent = "Until then the files use voice.example.org.";
      box.append(s, p);
      return;
    }
    const list = r.errors.length ? r.errors : r.warnings;
    if (!list.length) return;
    if (!r.errors.length) box.classList.add("warn");
    const s = document.createElement("strong");
    s.innerHTML = '<svg class="icon" aria-hidden="true"><use href="#i-alert"/></svg>';
    s.append(r.errors.length ? "The relay would refuse these files" : "The relay starts, and warns");
    const ul = document.createElement("ul");
    for (const p of list) {
      const li = document.createElement("li");
      const b = document.createElement("button");
      b.type = "button";
      b.textContent = label(p.key);
      b.addEventListener("click", () => goTo(p.key));
      li.append(b, ": " + p.text);
      ul.append(li);
    }
    box.append(s, ul);
  }

  function goTo(key) {
    if (FIELD_OF[key] || ROW_OF[key] || key === "server_name") {
      setMode("quick");
      const el = $(FIELD_OF[key]) || document.querySelector('input[name="' + ROW_OF[key] + '"]');
      if (el) {
        el.scrollIntoView({ block: "center" });
        el.focus({ preventScroll: true });
      }
      return;
    }
    openKey(key);
  }

  function openKey(key) {
    setMode("advanced");
    const it = adv[key];
    if (!it) return;
    it.row.scrollIntoView({ block: "center" });
    const target = it.c.input || (it.c.tagName === "DIV" ? it.c.querySelector("input") : it.c);
    if (target && target.focus) target.focus({ preventScroll: true });
  }

  // ── Modes ───────────────────────────────────────────────────────────

  const MODES = ["quick", "advanced", "reference"];

  function setMode(m, fromHash) {
    mode = m;
    for (const x of MODES) {
      const on = x === m;
      const tab = $("t-" + x);
      tab.setAttribute("aria-selected", String(on));
      tab.tabIndex = on ? 0 : -1;
      $("p-" + x).hidden = !on;
    }
    $("setup").classList.toggle("wide", m === "reference");
    $("head-note").textContent = HEAD_NOTE[m];
    $("status").textContent = m === "reference" ? "Reference: every key" : statusText;
    if (!fromHash) history.replaceState(null, "", m === "quick" ? location.pathname : "#" + m);
  }

  function tabKeys(e, list) {
    const tabs = [].slice.call(list.querySelectorAll('[role="tab"]'));
    const i = tabs.indexOf(e.currentTarget);
    const n = e.key === "ArrowRight" ? i + 1 : e.key === "ArrowLeft" ? i - 1 : e.key === "Home" ? 0 : e.key === "End" ? tabs.length - 1 : null;
    if (n === null) return;
    e.preventDefault();
    const t = tabs[(n + tabs.length) % tabs.length];
    t.click();
    list.querySelector('[aria-selected="true"]').focus();
  }

  function fromHash() {
    const h = decodeURIComponent(location.hash.slice(1));
    if (h.indexOf("ref-") === 0 || h === "reference") {
      setMode("reference", true);
      const row = $(h);
      if (row) row.scrollIntoView({ block: "center" });
    } else if (h === "advanced") setMode("advanced", true);
    else if (h === "quick" || h === "") setMode("quick", true);
  }

  /** A strip that scrolls fades the edge that hides something, and only that one. */
  function watchEdges(el) {
    const mark = () => {
      const max = el.scrollWidth - el.clientWidth;
      el.classList.toggle("fade-start", max > 1 && el.scrollLeft > 1);
      el.classList.toggle("fade-end", max > 1 && el.scrollLeft < max - 1);
    };
    el.addEventListener("scroll", mark, { passive: true });
    window.addEventListener("resize", mark);
    el.markEdges = mark;
    mark();
  }

  // ── The loop ────────────────────────────────────────────────────────

  let statusText = "";

  function set(change) {
    change();
    render();
  }

  function touch(key) {
    touched.add(key);
    render();
  }

  function render() {
    const r = G.build(schema, a, { version });
    last = r;
    const v = r.values;
    syncQuick(v);
    renderDefaults(v);
    syncAdvanced(v);
    renderFiles(r);
    renderProblems(r);
    $("run-note").innerHTML = RUN_NOTE[a.target];
    const f = r.files.find((x) => x.id === fileId);
    $("secret-note").innerHTML =
      f.text.indexOf(GENERATE) >= 0 && f.id !== "script"
        ? "<code>&lt;generate&gt;</code> marks a secret: setup.sh makes each with <code>openssl rand -hex 32</code> on the server. Copying this file alone, do the same by hand; the relay refuses to start while one is left."
        : "";
    const errs = r.errors.length;
    const warns = r.warnings.length;
    statusText = errs ? errs + (errs === 1 ? " thing" : " things") + " to fix" : warns ? "Ready, " + warns + (warns === 1 ? " warning" : " warnings") : "Ready";
    statusText += " · " + r.files.length + " files";
    if (mode !== "reference") $("status").textContent = statusText;
  }

  fillPresets();
  bindQuick();
  buildAdvanced();
  for (const m of MODES) {
    $("t-" + m).addEventListener("click", () => setMode(m));
    $("t-" + m).addEventListener("keydown", (e) => tabKeys(e, document.querySelector(".modes")));
  }
  $("copy-file").addEventListener("click", () => {
    const f = last.files.find((x) => x.id === fileId);
    copy(f.text, $("copy-file"), "Copy");
  });
  // A script the relay would refuse is no setup: go to what is wrong instead of copying it
  $("copy-script").addEventListener("click", () => {
    touched.add("address");
    touched.add("ownCert");
    touched.add("ownKey");
    render();
    const n = last.errors.length;
    if (n) {
      const label = $("copy-script").querySelector("span");
      label.textContent = n === 1 ? "Fix 1 thing first" : "Fix " + n + " things first";
      setTimeout(() => (label.textContent = "Copy setup script"), 2400);
      goTo(last.errors[0].key);
      return;
    }
    copy(last.files.find((x) => x.id === "script").text, $("copy-script"), "Copy setup script");
  });
  $("download").addEventListener("click", () => download(last.files.find((x) => x.id === fileId)));
  window.addEventListener("hashchange", fromHash);
  document.querySelector(".out").hidden = false;
  render();
  fromHash();
  // On a narrow screen the site's tab strip scrolls: start it at this page's tab
  const strip = document.querySelector(".tabs");
  const here = strip.querySelector('[aria-current="page"]');
  if (strip.scrollWidth > strip.clientWidth) strip.scrollLeft = here.offsetLeft - parseFloat(getComputedStyle(strip).paddingLeft);
  watchEdges(strip);
  watchEdges($("files"));
})();
