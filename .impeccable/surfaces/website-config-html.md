---
version: 1
slug: "website-config-html"
primary_target: "website/config.html"
related_targets: []
---

# Surface brief: server setup page (website/config.html)

Mode: Operate. Audience: the one technical person in a group who will run the relay, on a desktop, copying to a server's root shell. Job: get a working relay (config, certificate, channels, service or container) without reading the docs first, and find every other key when they need it. Task frequency: once per server, revisited for a change. Constraints: the page makes no request but its own files; no cookies, no storage, no secrets made in the browser (`<generate>`, filled by setup.sh); keys, defaults and limits come only from website/config/schema.json through generate.js; the relay refuses unknown keys, so nothing on the page may write one. Owner decisions 2026-12-01: own page, Quick (six questions) / Advanced (every key) / Reference, full guided setup, secrets on the server.

## Direction contract

THESIS: The setup page is the server browser's Create-server dialog: settings as rows on the left, the server's own files live on the right, one action to take them away. It refuses the step-by-step wizard and the docs page of copy-paste blocks.

OWN-WORLD: VoIPC night inside the site's window chrome. Hairline rows at the list's measure, Barlow Semi Condensed for labels, tabs and headings, JetBrains Mono for values, keys and the console, the system face for help text. Every choice and selection is ink (raised charcoal, ink ring); mint is spent on Copy setup script alone. A line the last answer changed is raised in the console and stays raised until it has been on screen.

STORY: The operator answers six rows and watches each answer land in the file beside it, copies one script, runs it as root, and has a relay with its certificate, channels and service; Advanced and Reference hold every other key, each linked to its row in the docs.

FIRST VIEWPORT: Title bar and site tabs with Set up current; a bumper row "Set up a server" with the Quick / Advanced / Reference switch at its right. Left column (5fr): six rows (Address, Where it runs, Certificate, Server name, Channels, Accounts), each label, control and one line of effect, then the defaults used. Right column (6fr), sticky: the console with file tabs (setup.sh, server.toml, server_settings.json, voipc.service), Copy setup script and Download under it. Status bar: problems, file count, version.

FORM: host-a-server dialog, 1 of 7 grounded candidates (first hand; the owner picked it), seed:ed34920d71a7ac7b. Raises kept from declined challengers: gate board (a changed line stays lit until noticed), transit map (the chosen way to run it in focus, the others still in view).

FINISH: unreviewed and undocumented is unfinished; this build ends with the finish review, the verdict, DESIGN.md, and every shipping raster carrying its provenance
