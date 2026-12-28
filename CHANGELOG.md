# Changelog

All notable changes to VoIPC are documented here.

## [1.18.3] - 2026-12-28

No protocol change: talks to 1.17.0 up to 1.18.2 apps and relays as 1.18.2 does. **Update your server and your app**, in
either order.

### Security
The smaller findings of the same review, of the server and of the apps. We know of nobody who used any of them.
- **On a server with accounts, names like `admin`, `mod` or `support` are nobody's**, neither a guest's nor a display name.
  Nor is a name that looks like somebody's account with a mark after it, or with a capital I for an l. A guest who had one
  picks another.
- **A device you remove is out at once**, also while it is just signing in. Whoever the server's owner signed out can no
  longer add a device or two-factor codes in the minutes after.
- **A banned account keeps no seat in a channel's history**, whatever it was doing when the ban came.
- **An invite link cannot start people in a group with a privilege its maker does not have.**
- **An anonymous room gives away less**: the server's answers no longer hint at who is in one, or that somebody there is staff.
- **You see and hear the screen share you chose to watch**, and nobody else's in its place.
- **A message that came as a member's copy says so everywhere**: in quotes, in search and among the pinned ones too. Such a
  copy can no longer make a message you received yourself disappear early.
- **A report shows when your own copy was written**, if it names another time.
- **Forgetting an account in the browser is final.** While you were still signed in, the browser wrote back which chats you
  had cleared and how far you had read.
- **A server can show at most five invites at once**, and a long name no longer covers the window. One person's many
  invites push out their own, not somebody else's.
- After a sign-in through a provider, remembering the device and turning on two-factor codes ask you to confirm it's you
  once 15 minutes have passed.
- The desktop app's page can call fewer of the app's functions, and a line in the app's log is always one line.
- Many small limits on the server are tighter: what a connection may take before it signs in, attempts at a channel's
  password, asking for keys, and switching a share on and off.

### Fixed
- **Turning the chat history on, or unlocking it, in the middle of a session keeps what you received before.** It was
  replaced by what the file held, and the server's logs did not bring it back.
- **Settings and keys the app cannot open for a moment are not written over.** A backup or a virus scanner holding the file
  at the start could cost you your servers. The app now says so and saves nothing until its next start.
- One person who sends you a lot no longer uses up what others behind the same address may send you.
- A password change that was cut off halfway could leave the new password with a vault only the old one opened.
- A screen share you asked for in one room no longer starts in the next one, if you moved in between.
- Windows: the app follows a camera that changes its picture size while it runs.
- The app says so and stops when it finds no folder of its own for its files, instead of using a shared one.
- Moving from Discord: the plan says when somebody was kept out of a channel by name and could read it here, and a
  webhook's old posts say "(webhook)" behind their name. Posts moved earlier stay as they are.

### For whoever runs a server
- `voipc-server db backup` copies the database as it is. A newer binary migrated it first, so the copy was no way back.
- Restoring a SQLite copy: move `voipc.db-wal` and `voipc.db-shm` away with the old database
  ([OPERATING.md](docs/OPERATING.md#7-backups)). The server now leaves none behind when it stops.
- A self-update that is interrupted at any point is still undone if the new version does not start. Servers and apps take
  release candidates only if they are meant to.
- The inbox for problem reports (`tools/inbox`), if you run your own: one network can no longer use up its day.

## [1.18.2] - 2026-12-27

No protocol change: talks to 1.17.0, 1.18.0 and 1.18.1 apps and relays as 1.18.1 does. **Update your app.** On the server
only the browser page changed, which it hands out: update it for the people who use VoIPC in a browser.

### Security
The second half of the same review, this time of the apps. We know of nobody who used any of them.
- **A warning about somebody's key or account can no longer be hidden.** It says the same whatever the name is, stays on
  the screen until you close it, and a line of it stays in your conversation with that person. Several at once share one
  message.
- **If you chose to keep no copies on the server, it stays that way.** A server could bring back an older copy of that
  choice, or of your blocked list. Now yours stays, and the app tells you.
- **A camera still starting when you close the window stays off.** It could come on afterwards, with no window showing it.
- **A game that hangs no longer holds your push-to-talk**, and one that drove your channel lets go the moment you leave it.
- **A camera can cost the people who see it only what a camera needs**, not as much as a screen share.

### Fixed
- One message with an impossible date no longer stops its whole conversation from showing.
- A very long poke no longer covers the window and its OK button.
- A game no longer takes you back out of a room you just made, or one you were invited to.
- Linux: another program on your computer could cut VoIPC off from the desktop, so notifications stopped and links no
  longer opened (in a library we use, RUSTSEC-2026-0724).

## [1.18.1] - 2026-12-27

No protocol change: talks to 1.17.0 and 1.18.0 apps and relays as 1.18.0 does. **Update your server**; the apps can
follow when it suits you.

### Security
These come from a review of the server. We know of nobody who used any of them.
- **Taking somebody's rights away, kicking or banning them now holds from that moment**, also while they are just signing
  in or have messages on the way.
- **Guests can no longer take every seat.** A server with accounts keeps some for people who have one, and whoever holds a
  privilege gets in when it is full.
- **A voice room no longer waits for keys from an app that does not answer.** After about half a minute somebody else in the
  room takes over.
- **Connections that read nothing can no longer fill the server's memory**, and a few of them no longer hold up everybody's
  file downloads or key changes.
- **Nobody can be pushed off the server by a flood of large direct messages.** What one address may send one person is
  limited in size, not only in number.
- **A screen share is counted by what it sends**, not by the size it announced, so shares cannot take the bandwidth voice
  needs.
- **Outside an anonymous room you see how many are in it, not their pseudonyms any more.** Members and admins see them as
  before.
- A ban by id no longer hits a moderator who has yet to enter the two-factor code.
- Requests without a token no longer lock the game link out, and wrong game tokens no longer lock out the admin token.

## [1.18.0] - 2026-12-27

No protocol change: talks to 1.17.0 apps and relays as 1.17.0 does.

### Security
- **Update your server: somebody who never signs in could fill its memory.** A connection that stopped in the middle of
  opening a stream was given up by the server but stayed open for as long as its sender answered, outside every limit.
  200 of them took 230 MB here, and nothing ended them. Every server up to 1.17.0 has this, and so do the 1.18.0
  release candidates before rc.9. Now such a connection is closed after 10 seconds (wtransport issue #330).
- **A picture that says it is tiny can no longer take up hundreds of megabytes on your device.** A WebP could say it is
  1 x 1 and hold one of 16383 x 16383, or bring a gigabyte of tables for a single pixel, and a PNG could carry a colour
  profile that unpacks to any size. The WebPs are refused now, the PNG is read without its profile. A small JPEG could
  also keep the app busy for minutes; it is refused as well.
- **Nobody can make a whole call almost silent any more.** A changed app could send a voice so loud that everyone else
  became hardly audible, and turning that person down did not help. What comes in is now limited to what a real voice can
  reach, in the apps and in the browser, and turning somebody down works again.

### Added
- **"Tell the developer".** Settings, About, the connect dialog and every error message that offers it open one dialog:
  your words, a contact if you want an answer, and below them the technical details, which go along only if you tick
  them. "Show exactly what is sent" shows the text. Send seals it on your device to the developer's key, so the server
  that takes it in cannot read it, and gives a reference such as `K7Q4-9FMX` to name later. Nothing is ever sent without
  that press. If sending fails, "Try again" and "Save as file" are there. After a crash the app asks once, at the next
  start. A build without an inbox set (a fork's, say) offers the file and the GitHub issue only.
- `tools/inbox`: the small service that takes these reports in, for whoever builds their own VoIPC.
- **The Android app sends your camera**, front or back. The button sits beside "Hold to talk"; while the camera is on, a
  second one turns it round. The picture turns with the phone's screen, so with the rotation lock on hold it upright. Only your own view of the
  front camera is mirrored. Android asks for the permission at the first press, and if it blocks the camera the
  message leads to the right page of its settings. The camera goes off while the app is not on screen or the phone
  is locked, and comes on again when you return to the same call; after a lost connection it stays off, and the app
  says so. The screen stays on while your camera is on. The test in Settings works there as well.
- Phone browsers have the same button to turn the camera round, and start with the front camera.
- **Camera quality.** Settings, Voice & video, Cameras: 720p, 540p or 360p, on the phone, in the desktop app and in the
  browser, also while the camera is on. 540p is the default; until now every camera sent 360p, which looked coarse shown
  big. It takes about 500, 380 or 270 MB an hour. With three or four cameras on in the room yours goes out at 540p at
  most, with five or more at 360p, so a full room costs nobody more than before. A weak link steps the picture down as it
  did, and back up to your pick.
- **"Send again" for a message that may not have arrived.** When the connection drops as you write, the message says so.
  Before, it stood there as if it had been sent.
- **The apps have sounds of their own.** Join, leave, message, poke and the rest play a built-in tone on Windows, Linux
  and Android, as they did in the browser. Settings, Sounds & alerts turns each one off, plays it, or on a computer takes
  a file of yours instead.
- A click on a notification brings VoIPC to the front and opens that conversation.
- "While you were away": one notification for what came while the connection was down.
- An invite into a room rings and shows a notification.
- "Copy server link" in the lobby's menu, to invite people before there is a channel.
- Screen readers hear new messages in the open conversation and how many are unread on each server, and every list, slider
  and button of the voice settings and the audio setup has a name.

### Changed
- **New installs talk with the right Ctrl key** instead of Space, which also typed a space into the chat. Your own key stays
  as it is, and the browser keeps Space.
- **One account on two devices: the one you are using stays.** A computer that woke up or got its network back took the
  account and the call away from your phone, and could sit in the room with an open microphone. Now it waits, says "You are
  signed in on another device" and has a button "Come back here". Signing in by hand takes over as before. (Needs a server
  with 1.18.0 as well.)
- **On a phone, Enter starts a new line** and the button sends, also when you edit a message. Computers stay as they were.
- **A phone stops loading a screen share about 20 seconds after you leave the app or the page**, and goes on when you come
  back. A share with sound plays on.
- The apps remember your last server from the start. To turn it off, untick "Remember connection details" when you
  connect; a setting you have stays.
- **One click turns the camera on**, as in Discord. The preview dialog that covered the app is gone: your own tile
  shows your picture. The arrow beside the camera button picks the camera, which is remembered, and leads to the
  camera settings; a camera unplugged since gives way to the system's choice. A camera still opens only on that
  click, and its device still closes when it goes off.
- **Settings, Voice & video, Cameras:** the camera to use, a test picture in or out of a call (only on this
  screen), and the data saver for other people's cameras.
- **Screen shares and cameras in one call view**, as in Discord. Shares and people are tiles in one grid that
  fits the room. A click on a camera or a share shows it big, with the rest in a strip under it ("Show big" for
  the keyboard; Escape, Back or the same click brings the grid back). A share you start to watch shows big at once,
  and "Show everyone" keeps it playing small in the grid. The Stage layout's stage is this view. The Modern layout
  shows it in the centre pane through its new Call button, with the channel list and member list still beside it,
  and a watched share no longer covers the whole window. Your own share's floating preview appears only where no
  call view is on screen.

### Fixed
- **Animated WebP emotes and pictures leave no trail behind them**, as many from 7TV did. An emote added to a server
  before keeps its trail: remove it and add it again.
- **An Android phone sends its camera at full speed at 720p.** It scaled a picture that already had the right size and got
  to about 17 a second on a Pixel; now it sends every picture the camera gives.
- **A phone held sideways shows what you write.** With the keyboard up, the message box, a message being edited and the
  search field lay under the talk button or had no room at all, and on a new Android WebView the letters came out
  backwards.
- **A phone turned on its side gives a watched share the room.** With the chat open next to nothing of the picture was
  left, and the share's own bar took three rows. The chat's button opens it there, and upright it is as you left it,
  attached files and a begun answer included.
- **Turning on two-factor codes no longer makes the server forget the device you do it on.** Somebody who came from Discord
  and has no password could not get in again without the recovery key.
- **A password or option changed in the app on a channel from `channels.json` survives a restart of the server.** The room
  stood open again after it, and nobody was told. The server writes the change into the file; where it cannot, the app says that the
  change lasts only until the restart.
- **After a backup of the server is restored, messages written since reach devices that were away**, and every device gets
  its voice back. Run `db new-incarnation` after the restore, as the guide says.
- **Windows: talk, mute and deafen keys outside the window go by the key's place on the keyboard.** On German and other
  non-US keyboards keys like ^, ö, Y or Z worked in VoIPC only, and another key opened the microphone elsewhere. If you
  picked a wrong key because it happened to work, choose your key again. Accents typed in other programs come out right, and
  push to talk works at the first press again after you let the key go over VoIPC's window.
- Watching a share that cannot be opened no longer keeps a whole processor core busy.
- **After a reconnect VoIPC says when you are not back in your voice room, and why.** A connection that drops twice in a row no
  longer loses your call, and the direct message you had open comes back.
- Signing in or making an account works while you are connected to that server as a guest. The form closed as if it had
  worked.
- "Trust it and connect" keeps the password you typed, and "Forget pinned certificate" is offered also when a server
  changed to a certificate of its own.
- Kicked, banned or signed in somewhere else: you hear it and get a notification.
- "Forget" asks first when your account has no password, and says what you need to get back in.
- **A download goes on when you scroll on or change the channel**, and its card shows how far it is.
- What you read and answered on one device no longer shows as unread on your other one.
- A wrong channel password is said in the password window, where you can type it again.
- Two admins who edit the same group no longer overwrite each other: the form takes in what the other one saved, and says so.
- **Unban lets the person back in.** A ban covers the account and the address, and Unban on the account left the address
  banned. An old list's Unban button can no longer lift somebody else's ban.
- **Interface scale: at any size the window is filled exactly.** Above 100% the chat box and the call's buttons were below the
  edge and Settings could not be closed; below 100% a strip stayed empty. Menus open where you click, and what you drag
  (the sidebar's edge, people in the room, a zoomed share) follows the pointer.
- Phones: a swipe that starts on the messages or the channel list opens the side panes too, and a slow one no longer needs
  two thirds of the screen.
- Ctrl+M (mute) and Ctrl+D (deafen) also work while you write a message, and holding them no longer switches back and
  forth. On Windows your own mute and deafen keys also work while VoIPC is in front.
- In the audio setup, picking another speaker while the voice plays moves the voice to it.
- Your own speaking light goes off when the microphone stops bringing sound, and the warning that it did not open goes away when the
  talk key works from another program.
- Linux: a keyboard that comes back (KVM switch, Bluetooth, dock) has its talk and mute keys after about two seconds.
- Linux: very large pictures can be shared (an 8K screen, or three 4K monitors as one desktop), and a share your system
  refuses ends with the reason.
- Switching the shared window keeps the resolution and frame rate you chose.
- The update button shows how far the download is, and one that stands still fails after a minute.
- A camera that stops sending says "No picture right now" instead of standing still.
- Sounds play on the speaker chosen in Settings.
- Several messages at once: the newest one is still notified, two seconds later.
- A refusal by the server, such as "Permission denied", no longer offers to tell the developer.
- Android: switching the navigation buttons or bold text no longer throws you out of a call. The volume button talks only in
  a call with push to talk, a mention in the background sounds once, and the word that a phone call muted you stays until
  you unmute.
- **Muted on a phone: tap "Unmute to talk" and you are back.** The Modern layout's phone bar has a mute button.
- Phone browsers: your camera goes off when you leave the page and comes back with you, and pulling down no longer reloads it.
- **The move from Discord: who left there between two runs loses the groups they had from it**, as long as nobody opened their
  account yet. Only when Discord's member list came whole. The end screen counts opened accounts of people no longer there.
- **Server Booster and the roles of Twitch, YouTube or Patreon subscribers come over from Discord.** On a server moved before, a
  later run makes the group; add it to the channel by hand.
- Names in Cyrillic, Greek, Japanese and other scripts may be 32 characters long, as the field says. They were refused as too
  long from 17 letters on, or 11.
- An invite that no longer works says so, and goes away when its channel is deleted. Who loses the last free place in a room to
  somebody else reads why they are in General.
- An admin's click and a guest's sign-in get an answer when the server's database fails, and an emote the server could not
  save is refused with the reason. It looked fine until the next restart.
- Stored direct messages to somebody whose account the operator gave back to them can be read by them again.
- Browser: cancelling a sign-in says so, and a browser that could not store its key (a full disk, a private window) says that it
  will not be remembered.
- After a restored backup you can change your blocked list and your choice about cloud copies again.
- Relay: the log and the Load tab say from 14 days before when the server's certificate ends. The Load tab counts dropped
  UDP datagrams under the systemd unit from the guide; it always showed 0 there.
- Relay: browsers whose clock is behind the server's connect right after a server restart, and a server that slept for a week
  lets browsers in again.
- The server setup page: on Fedora, RHEL and relatives a relay that updates itself starts, Docker can read its folder, and
  certbot's renewal is switched on. The script no longer says "Done" when the server does not answer.
- A phone held upright sends its camera in full size: 360 pixels wide, not 202. In a wide tile all of it shows, where only a
  strip across the middle did.
- **The app never gives a server up by itself.** After five minutes without a connection it closed the server for good and
  asked you to connect by hand; a laptop that slept through a wait gave up as it woke, without one try. Now it tries
  about once a minute for as long as it takes, at once when the network or the window comes back, and there is a "Try
  now". You are told once. The call is rejoined only after a cut of under five minutes, counted from the server's last
  answer, so no microphone opens hours later: the app names the room instead. Connecting by hand meanwhile counts at
  once; it was ignored before.
- **A restart of the server no longer throws browsers out of the call.** They reconnected but stayed outside the voice
  room; the apps went back in. Now both do.
- **After a lost connection the app says that your camera or screen share is off now.** You were back in the call, both were
  off, and the message said only "Reconnected to server", so you could go on presenting to nobody.
- **Linux: a screen share carries the computer's sound again.** With newer PipeWire systems it went out silent, and nobody
  was told. It is off until you tick "Share this computer's sound (the call is in it)". On every system a share whose
  sound fails now says so.
- **A microphone that does not open is tried again every 5 seconds.** It stayed off for the whole call while the bar said
  "always on". If the system or the browser blocks it, VoIPC says where to allow it and offers "Try again".
- **"Talking" and "Microphone always on" show only while your microphone is open and heard**, in every mode, never while muted.
- **A short hiccup of the sound system no longer restarts your microphone or speakers.** Each restart was up to a second
  of silence in the call.
- One message for each microphone or speaker problem, gone when the device is back.
- Linux on Wayland: the settings say when the talk key works only inside the window, and why.
- Shorter device lists on Linux, without names that are no real device.
- The screen stays on while you watch a share or a camera.
- Closing the screen picker no longer shows an error.
- **Android: a call survives a lost connection with the screen off.** The app stopped its call service at the drop, and
  Android lets no app start one from the background: the phone slept and the call was gone, or the app crashed. The service
  now stays up while the call is being got back, and its notification says "Reconnecting to #room".
- Android: a microphone you allow later in the system settings opens when you come back to VoIPC, without a press.
- Android: "Volume key as push-to-talk" is remembered after the app was closed.
- Android: the settings say that messages wait until you open VoIPC when you left it outside a call.
- **Two-factor codes can be set up on a remembered device.** It answered every code with "Sign in with your password first".
  The setup now asks for the password where it is needed.
- **A connection that ends while a new recovery key, password or codes are on their way no longer closes the dialog without
  a word.** The new key stays on screen, with how to find out which one works.
- **A ban by address cannot lock out the admin who sets it.** With two people behind one router the ban is refused, with the
  reason.
- **An account's history keeps what matters.** Sign-ins pushed bans and group changes out of the newest 100.
- Admin, Users: a group's box shows what the server holds, also when the change was refused.
- The move from Discord: "Check again" works after the bot was invited, without pasting the token a second time. The invite
  link has "Copy" and "Open in browser". A check that takes too long is ended, so the next one starts, and an old error is
  not shown again as a new one.
- **Relay in Docker: people with IPv6 keep their own address.** The setup page, the guide and the README now use
  `--network host` for ports from 1024 up. With `-p`, Docker hands every IPv6 caller over under one address, so one ban or
  limit hit them all.
- Relay: an update whose download broke is tried again after an hour. It was given up until the next version.
- Relay: it names a setting in `channels.json` it does not know, and says so when a `server.toml` lies in the folder but was
  not given with `--config`.
- Relay: the minute's log line counts the sessions over the TCP fallback, and the guide says how to test UDP. The health
  check alone does not.
- **An answer that no further try changes is asked about at once.** A changed certificate, a ban, a server that now needs
  an account or a device it no longer remembers was tried again for five minutes, with advice for a button that was not
  on screen. The connect dialog now opens on that server with the reason and the right buttons.
- **A changed password no longer locks your other devices out with a warning about links.** They were told that the
  sign-in "was not made on this connection", again and again. They now ask for the password, on the right server.
- **A server with its own certificate can be reached in one press.** The first connect ended in TLS words and a box to
  find. The dialog now says what it is and offers "Trust it and connect". A certificate that ran out, or one for another
  address, is named as that.
- **A server this device reached with a public certificate is no longer trusted unseen with another one.** Somebody
  between you and it could show one of their own. The app now remembers such servers beside the pinned certificates and
  warns; "Accept self-signed certificates" alone does not get past it.
- **One VoIPC at a time.** Starting it again brings the running one to the front. Before, closing it to the tray and
  clicking the icon started a second one, and the two overwrote each other's settings and history. (A second one with a
  settings folder of its own still starts.)
- **Linux desktops that show no tray icons** (GNOME without its extension): closing the window no longer makes the app
  vanish with the call and the microphone on. In a call it is minimized, otherwise it quits.
- A server whose IPv6 address does not answer is reached over IPv4: the first address used up all the time there was.
- A click on a server's icon signs in with your account there, not as a guest.
- The address field takes a pasted link, and the invite field a plain server address.
- "Continue with Discord" (and other providers) survives a connection lost while you are in the browser.
- F5 and Ctrl+R in the Windows app no longer end the call and leave every server.
- Browser: on an iPhone or iPad that cannot run VoIPC, the text no longer sends you off to install another browser there.
- Stage layout: "· TCP" stands beside the round trip while a server is reached over the TCP fallback, as in Modern.
- **A half-written message stays in its chat** while you look at another one, and when the connection drops.
- **A long text is no longer cut at 2,000 characters without a word.** The box says how long it is and waits until it fits.
- **Chat history or settings that cannot be saved are said**, with the folder and the reason, until it works again.
  Settings that could not be read are kept beside the new ones.
- Messages in the open chat count, sound and notify while you look at another window.
- Notifications show no name and no text while you share your screen.
- Someone you blocked can no longer make the taskbar flash.
- **Several files sent at once stay in their chat.** If you opened another conversation while they went, the rest was
  posted there, a file for one person into a channel for instance. Now the rest stops, and the app says so.
- A file that failed to upload after you changed the chat says so, and its caption stays in the chat it was for.
- Enter that picks a word in a Japanese, Chinese or Korean input method no longer sends the message.
- Your own direct message, sent from another place while a different chat was open, took that other chat's timer.
- The words for keys that are missing, posts the server refused, a forgotten history password and a reset account say what
  happens and what to do.
- Browsers on phones no longer offer notifications they cannot show.
- **Errors say what happened and what to do next**, in one set of words for the whole app. Before, many showed the
  program's own text ("os error 111"). A message can now carry a button: try again, open the settings, tell the
  developer.
- **A view that breaks no longer leaves a blank window.** It says so, offers to try again and to tell the developer. A
  desktop app that cannot start at all shows a message box with the reason.
- **The problem report leaves out more:** Windows user names with a space in them, names without quotes, the address of
  a failed connect, folder and file names, device names and channel descriptions.
- **The `.deb` installs on Debian 13 and Ubuntu 26.04.** It asked for a package that those systems call
  `libturbojpeg0`. Every release is now installed and started on Debian 13, Ubuntu 26.04, Fedora and Arch before it goes
  out.
- "Check now" for updates says when the check failed; it used to say you are up to date. When a server needs a newer
  app and the update cannot be fetched, the connect dialog has a button that opens the download page.
- Stage layout: the bar that turns a sound the browser paused back on is there too, and so are the reasons why you can
  only listen.
- In a channel where you may only listen, the talk button says so and why, on the phone too.
- An invite link into a voice channel asks its question after the first-run steps, not on top of them. Copying an
  invite names the text channel you are reading, not the voice room you sit in.
- A greyed-out camera button says why it is greyed out when you press it.
- A video or a sound the device cannot play says so. In the Linux AppImage the player stayed empty, without a word.
- The red of error texts and dangerous buttons is easier to read in the Navy, Slate and AMOLED themes.
- **Linux AppImage: sound, screen share and cameras work outside Ubuntu and Debian.** It carried Ubuntu's ALSA and
  PipeWire libraries, which look for their plugins in Ubuntu's folders. On Arch or Fedora with PipeWire's default setup
  nothing was heard, the microphone did not open, and no screen or camera could be captured. It now uses the system's
  own. The `.deb` never had this.
- **The desktop camera works on Linux.** In 1.17.0 it never did, for three reasons. It looked for the camera once,
  before the desktop portal had let it be seen ("No camera was found."). The camera's pictures came in a kind of
  buffer that PipeWire does not hand between programs, so the camera opened but sent no picture. And every portal
  refusal read as the browser's "The camera was not allowed. Allow it for this page", with no dialog ever shown.
  Now an installed app outside a sandbox (.deb, AppImage) opens the camera through the session's PipeWire, with no
  portal (Flatpak and Snap keep the portal), and still keeps GNOME's camera privacy switch: when it is off, the
  button says so. The app picks the camera's size and rate as on Windows, and asks for buffers it can read. An open
  answers once the first picture came, within 5 s, and a camera that stops sending for 5 s is turned off with the
  reason. Each failure has its own words (the privacy switch, a camera gone), and the problem report gains a "Linux camera" line: the PipeWire and WirePlumber versions
  and the cameras seen. Run for real on CachyOS (KDE, PipeWire 1.6) with a USB camera: 20 opens of 20, the first
  picture after about 340 ms; in the release app, one click on, a camera picked while on, off (its device closed),
  the Settings test, and a browser in the same call drew it (1015 of 1017 pictures). Ubuntu 24.04 and Windows: not
  run yet.
- **A double click on the voice room you are in no longer breaks the call.** Since 1.17.0 a join of the room you
  stand in was sent to the relay: a double click on its row in the channel list, in both layouts.
  The relay left the room first and joined it again, which took your seat out of the room's keys. From then on you
  heard and saw nobody and nobody heard or saw you (voice, cameras, a screen share stuck on "Waiting for the
  stream…"), with nothing on screen to say so, until you left the call and joined again. The desktop app also
  stopped its own screen share at that click while the room still listed it as live. Now the app sends no such join
  and ends nothing, and the relay answers one from an older app with the room's list and changes nothing else.
- **Sound and pictures that do not open are said, and the app mends them.** When someone's voice, camera or
  share arrives and this device holds no key that opens it, after 3 seconds their tile shows a lock, the share
  viewer says so in place of "Waiting for the stream…", and one line names who it is and what to do if it stays.
  Meanwhile the app asks for the room's keys again every 5 seconds: the relay answers with the room's head and its
  whole list of seats, and a seat that was lost is given again. Run against a relay still on 1.18.0-rc.1: pictures
  were back 4 seconds after the seat was lost, where before they stayed gone for the rest of the call.
- **One viewer who cannot open a camera or a share no longer costs it its quality.** A tile with no picture
  asked its sender for a keyframe every second, so a camera watched by one such viewer sent a keyframe a second to
  everyone, and its sender stepped the quality down or paused it as on a weak link. A viewer whose pictures do not
  open asks for none.
- **A text channel's keys no longer get stuck after its keyholders change.** An account that keeps a channel's
  history is seated ahead of time. When its desktop then offered to hold the channel's keys before it had fetched
  them, the relay queued its seat to be seated a second time. No commit can seat a seat twice, so every Join that
  keyholder was asked failed the relay's own check, once every 30 seconds, for as long as the relay ran, and its
  deadlines counted as missed. The relay now promotes by the seat the offer names, and never asks a keyholder to
  seat a seat the channel already holds.
- **Your own share's preview costs what it shows.** The desktop app drew the preview at the stream's full size
  ten times a second whatever its box: a 1920x1080 JPEG for the 280-pixel card, about 2 MB a second through the
  page, beside your camera's and everyone's pictures. It is now drawn no wider than its box (in steps of 160
  pixels, at least 320), and at the stream's size only when you show it big: about a seventeenth of the bytes
  for the card, a fifth for a tile.
- In the Stage layout the call keeps at least 320 pixels beside the channel list when the room's chat is open:
  at the window's first size (800 pixels wide) the chat took all but a sliver of it.
- Linux camera: MJPEG pictures are read too. Most USB cameras send more than 640x480 at a fluid rate only that way, and
  one that sends nothing else could not be used at all.
- Linux camera: an AppImage started from a snap (a browser's downloads, a terminal inside a snap editor) no longer
  counts as a snap and so no longer asks the camera portal, whose answer for it was "No camera was found.": only a
  snap's own program does. A camera node that shows no role on PipeWire's registry is taken by its device name
  (`v4l2_input.…`, `libcamera_input.…`), and when no camera is found the log says what video PipeWire does show and
  which way the app asked. The released 1.18.0-rc.1 AppImage was run on Ubuntu 24.04's own PipeWire 1.0.5 and
  WirePlumber 0.4.17 with a USB camera: it lists the camera and picks its mode, so neither is why one Ubuntu
  machine found none; that machine's log is still to be read.
- A click on your own share's small tile shows it big, and the tile carries its "Your screen" name again: the
  picture lay over both (only the keyboard reached the button).
- A camera tile keeps its picture when the room's list arrives again: it put the avatar back over a picture that
  was still playing.
- The app's kept log now carries what the channel keys said (their state per channel, the room keys taken, each
  time media did not open and when it opened again), with no names and no keys, so a call that went wrong can be
  read afterwards.
- The desktop app's own reasons reach the page as they are, no longer turned into the browser's.
- A camera tile with no marks no longer shows an empty dark pill on its corner.
- In the Stage layout, a toast no longer covers the voice bar. At the bottom right it sat on the camera button and
  the volume, and a click there hit the toast instead.
- The performance check no longer tells a Linux user to start VoIPC with WebKit's DMA-BUF renderer on, which
  crashes on NVIDIA under Wayland. It says that the app decodes video itself there. A webcam under 24 fps is
  now said to be the camera's own rate, which most cameras lower in dim light.
- **The browser client loads in a sixth of the bytes.** The relay sent its page uncompressed, 10.7 MB with 3 MB
  of function names in it, and dropped a page connection after a minute at most: on a link under about
  1.4 Mbit/s the page could never finish loading. It is now about 1.7 MB (Brotli).
- A relay that runs out of file handles says so once and tries again ten times a second. It used to try without
  a pause: 850,000 log lines and 125 MB in seven seconds, on the machine that was also carrying the voice.
- **A watch the server refuses leaves the share you are watching as it is.** Before, the picture went away and
  nothing took its place. The view now changes when the server confirms the new share.
- **Your own share ends only when it should, and then whole.** Stopping a share you watched that had just ended
  could end your own as well. When the server ended your share, the browser went on capturing the screen and refused
  to share again. A room you could not join (a wrong password, a full room) left your share live and frozen. And a
  share whose sound failed lost its picture too.
- **Windows: a share ends when its window or monitor is gone**, with a line that says so. It stood frozen, still
  "live", for everyone watching. On Linux and Windows a capture that fails, or whose source went away before anyone
  watched, now ends the share too and says why.
- Stopping a share right after toggling mute or deafen many times in a row ends it: the server used to drop that
  stop, and then refused every new share as "already screen sharing". A start it drops for the same reason now says so.
- Browser: leaving the call ends your own share at once, not when the server answers.
- A second click on a share that is still starting no longer starts it over.
- "Switch source" still open when your share ends by itself now starts a new share, where it failed at every pick.
- The browser's own "Stop sharing" bar says that your share ended, and the share you watch goes on.
- Toasts go to the top of the window while a dialog is open: two of them lay over "Start sharing" and took its click.
- In a window under 720 pixels high, the desktop app's own 800x600 among them, toasts are at the bottom right again
  while no dialog is open. At the top an error that stays until closed lay over the Call, mixer and member buttons.
- A share's small tile beside a big one says whose it is, and its "Watch stream" button is no longer cut off.
- Desktop app: watching the same share again no longer reports the pictures in between as lost to its sharer.
- After a move or a leave the desktop app stops fetching the old share's pictures: it asked four times a second and
  kept a decoder open for as long as it ran.
- A person kicked out of a voice room, or put out by a gate change, gets their own row of the lobby and no longer
  everyone's: on a relay with 10,000 people online that was about 700 KB for each of them.
- The browser no longer makes a new canvas for every camera or share frame it scales down (up to 60 a second).
- **Container image:** `:latest`, `:<major>` and `:<major>.<minor>` never move back to an older release, and an
  image goes out only after it started and passed its own health check.
- **A click on a channel, a direct message or Message shows the chat again** in the Modern layout while the call,
  the mixer or the room is in the centre: before, nothing on screen changed. Beside a watched share it opens the
  docked chat.
- The chat docked under a share leaves the share its picture in a small window: at the desktop app's own 800x600
  only a strip a few pixels high was left of it.
- **Messages that arrive while the call hides the chat, or a share covers the whole window, count as unread and
  make their sound**, in both layouts.
  Modern's Call button shows a dot for them.
- "Show everyone" leaves full window and fullscreen. On a phone's browser the picture kept the whole screen with
  no button left to get out.
- On a phone in the Modern layout, a share in full window shows its whole picture and all its buttons again.
- Android: Back on a big share gives the grid back first, then stops watching. On a phone, "Watch" in a channel or
  member drawer closes the drawer, so the share is on screen and Back does not have to pass it.
- Looking at another channel no longer marks your own room's messages as read.
- Browser: a camera that another program holds no longer turns your camera off when you pick it. The one that was on
  goes on, and the app says why it did not switch.
- A camera test stopped right after it was started no longer leaves the camera on.
- The keyboard's focus stays on a share's tile when it goes big or small.
- The desktop app makes no preview of your own camera while nothing on screen shows it.
- **Voice no longer runs late behind a screen share started right after connecting** (browser, small uplink).
  The page timed its link with one ping while it was still starting up, which read 80 to 100 ms on a 45 ms link,
  and looked for a full uplink only past twice that. The share then filled the uplink unseen for 20 to 31
  seconds, with voice 50 to 80 ms later than it needed to be. The page now pings five more times, a second apart.
  The latency it shows is right from the first second too.
- **Cameras no longer shrink and pause on a healthy connection.** A viewer's Wi-Fi delay of 50 ms made the relay
  refuse every camera frame for 2 seconds, and the sender counted that one moment several times: three steps down,
  half a minute below full quality, many times in a call. Now a short delay stops no camera, and one lost moment
  lowers the picture by one step at most. On a test link with Wi-Fi delays every 4 to 8 seconds: no refusal, no step
  and no pause in 55 seconds, where before there were 4, 8 and 5, and 1,170 camera frames sent instead of 434.
  And when nobody talked, one hiccup kept every camera still until somebody did, up to half a minute: now 2 seconds.
  The price falls on a link too small for any camera (200 kbit/s), where the relay now takes longer to see that: in
  a four-minute call 5 % of the voice came more than 60 ms late, where it was under 3 %. Most of that is in the first
  minute; after two minutes it is about as before.
- **Your camera no longer shrinks or pauses while you share your screen on a good connection.** When both ran in step, the
  app took the moment in which each picture of the share sets off for a full line, and held back one camera picture after
  the other until the camera said "Paused". It now yields only when the share really waits.
- **Cameras come back after a screen share ends.** For a viewer whose link could not carry the share they stayed
  dark until that viewer reconnected.
- A viewer with a slow link stays on a media edge that works, instead of being moved off it after 10 seconds.
- On the TCP fallback, other people's cameras no longer run seconds late.
- Switching the camera in a phone's browser works where the phone opens only one camera at a time.
- A screen share no longer waits at the relay for a late frame of the same person's camera.
- Desktop app: more cameras fit beside a share over a long distance (96 frame streams at once, was 24).
- The server's Load tab counts cameras in the video the server sends. A camera watched counts 1.25 Mbit/s against
  `video_egress_mbit` with one or two on in the room, 0.95 with three or four and 0.7 with more (0.7 always before).
- The app's log says why a camera's level changed.
- **Coming back to a voice room quickly no longer leaves you or the room without keys.** Leaving and rejoining within
  a moment, or leaving just as you were made one of the room's keyholders, could leave people unheard for 5 seconds
  to a minute, or until they joined again. A new test plays 200 random runs of joins, leaves, kicks and lost
  connections against the relay: 26 of them ended with somebody without keys before, none now.
- **A voice room whose keyholder misses a request asks again after 3 seconds**, not 30.
- **A microphone switch that fails is tried again every second** in the browser, and a second pick made while the
  first is still opening counts. Before, you looked live and nobody heard you.
- **A dead connection over the TCP fallback is noticed within about 30 seconds** in the browser, not after two and a
  half minutes.
- A camera alone over the TCP fallback now times its link, so its quality steps down on a slow one and your voice no
  longer waits behind it.
- A relay whose database refuses a write waits longer between tries, up to a minute, instead of asking the apps again
  without a pause. When only the database's answer is lost, the relay looks again until it knows: a channel's keys
  used to stay stuck until the relay was restarted.

## [1.17.0] - 2026-12-18

Protocol 28: a 1.17 relay admits only 1.16 and 1.17 apps, so update the apps first. A 1.17 app still talks to
older relays, down to 1.0. 1.15.0 (protocol 27) and 1.16.0 (protocol 28) were never released: their changes come
with 1.17.0, listed at the end of this section, so from 1.14.0 this release brings better voice (1.15), a better
screen share (1.16) and cameras. The camera's messages and packet types were on the wire already in 1.16, so 1.16
release candidates and 1.17 mix (a 1.16 relay refuses a camera start in words, and the app hides its camera
button there).

**Help wanted: a Windows PC with a graphics card.** Cameras and the screen share were measured on Linux and on a
Windows test machine without a graphics card, never on a Windows PC with one. If you have one, please run Settings,
About, "Performance check" (also under the connect dialog; about two minutes, no server needed, nothing is sent), then
"Open GitHub issue" and attach the result file it saved. Anything wrong, in any app: Settings, About, "Report a
problem" makes a report file, with names and server addresses blanked, to read and attach to an issue. VoIPC sends
neither by itself.

Camera: people in a voice room can turn a camera on and see each other's, in the browser and the desktop app
(Android shows them), inside the end-to-end encryption: the relay forwards sealed frames and learns whose camera is on
and who watches whose, never the picture. A camera yields first, so voice and the screen share do not get worse.

### Security
- **Two advisories fixed in the lockfiles:** `serde_json` 1.0.157 (RUSTSEC-2026-0649, a `RawValue` read from a map
  that skips the JSON check; RUSTSEC-2026-0650, a nesting that gets past the depth limit and can overflow the stack).
  The relay has the affected `raw_value` feature through sqlx, the desktop app through Tauri.

### Added
- **A 1.17 relay carries cameras.** Anyone who may speak in a voice room may turn a camera on while the room's
  `cameras` option is on (on by default, set in the channel's settings or as `cameras` in channels.json, and kept
  across a restart; switching it off ends the cameras on there, and a camera ends too when its sender may only listen
  or is restricted), up to `[media] cameras_per_channel` (16) in a room; a viewer watches up to
  `cameras_watched` (9), each counted 0.7 Mbit/s against `video_egress_mbit` after the shares. A camera has its own
  budget at the relay (150 fragments a second) and its own queue and writer to each viewer, and a viewer short of room
  loses camera frames before share frames, whose frame streams also leave first: the share's own path is unchanged
  (1643 relay tests pass, every share test among them as before, and the browser lane's share and voice over QUIC and
  over the TCP fallback). Nothing measured live yet: no app sends a camera before the browser's step. Cost: per
  viewer, one more frame writer and one small admission per watched camera at the relay.
- **The browser sends and shows cameras** (its buttons and tiles come with the UI step). A camera opens to a local
  preview first and goes out only after "Turn on"; it is encoded only while someone watches (640x360 at up to 30 fps,
  600 kbps at most) and steps down by itself (480x270, 320x180, 15 fps, then a pause) when its viewers' links or its
  own uplink fall short, before the share would have to; a long round trip with room is no shortage (on a 200 ms one
  it keeps 640x360 at the fake camera's full rate, 426 pictures in 25 s, where it had stepped down and paused to 100
  at 320x180), and on the TCP fallback it waits while the link shows a queue and goes into the socket a little at a
  time behind the share, never more than 8 KiB of it ahead of voice. Its device is closed when it is turned off, on a
  refusal, on leaving or switching the room and on disconnect. Each camera watched has its own decoder, asked for only
  while its tile is on screen, nine at most, and a tile made again (scrolled back, the page shown again) takes no frame
  its viewer showed already, so a relay cannot play a camera's earlier pictures to it as live a second time (the
  desktop app does the same; narrowed, not closed: docs/THREAT-MODEL.md). Bench, a share and voice with a camera on against the same rows without:
  no share or voice figure moved beyond the bench's floor on a clean link, on a 6 Mbit/s one or on the TCP fallback
  over a 6 Mbit/s one (three runs a side, interleaved); on the capped link the camera paused for most of the run
  (14-49 pictures in 25 s) to leave the share its room, 124-203 at 320x180 on the TCP fallback. A camera's picture is
  not yet held to its sender's voice. Cost: one more encoder in the sending page, one decoder per watched camera.
- **A camera button, camera tiles and a data saver.** The voice bar has a camera button beside mute and share (in the
  browser and the desktop app): it opens a preview with the choice of camera,
  and only "Turn on" sends. While on it is lit, says how many watch and "Paused" when the link has no room, and a click
  turns the camera off; moving to another room or leaving voice closes an open preview. In the Stage layout a camera
  takes the place of its person's avatar on their tile, and while a share holds the stage the cameras go to a strip
  beside it; the Modern layout has a Cameras view (its header button, and it opens when you turn yours on, so you see
  what goes out). A camera mark shows beside whoever has one on.
  Admins can switch cameras off for a channel in its settings, and Settings, Voice & video, "Don't show other people's
  cameras" saves data on this device (their tiles keep the avatar and none of their cameras is sent to it). A refusal
  is said in plain words, and on a 1.16 relay the button goes. Only tiles on screen are asked for, so a camera
  scrolled away costs nothing. Not benched: the picture path is the browser step's. Cost: none while no camera is on.
- **The desktop app shows cameras.** On Linux and Windows the cameras in your voice room appear on their people's
  tiles; each camera watched has its own decoder and
  is asked for only while its tile is on screen, nine at most. On the Linux test rig nine cameras at 30 fps are all
  drawn (270 pictures a second of 270) for about 80 % of one core in all, most of it the window drawing them; a
  1080p60 share watched beside four camera tiles is drawn at 54.7-57.0 fps against 56.0-57.3 without them. While a
  watched share is drawn behind what reaches the window (under 93 % of its frames), the camera tiles give way: each
  hands the window only every second to fourth picture it decodes (decoding goes on), and every picture again once the
  share keeps up (96 %) or stands still (a slide left up: within 5 to 7 s). On the Windows test machine (2 CPUs, no
  GPU) four tiles beside a 1080p60 share now cost it 5.75 fps (43.0 against 48.75 drawn) where they cost 9.1 (37.8
  against 46.9), so a share there still draws worse with
  cameras beside it; on the Linux rig pinned to 2 CPUs, where they cost 1.7, the share drew 56.85 against 56.0. Not
  yet measured with a real webcam's picture (the test camera is a flat picture). The app now reads
  the relay's frame streams side by side, so a share's frame no longer waits behind a camera frame that the relay
  sends after it (with four camera tiles 2 of 8 ten-second windows had share frames waiting ~10 ms there). A window
  minimized or closed to the tray watches no camera: Windows kept such a window's page "visible", so four cameras
  went on being encoded and drawn for it; now their senders count no viewer within 0.3 s and the tiles come back
  within 0.3 s of the window (Windows test machine and Linux test rig). Cost: one decoder thread per camera watched,
  and a small picture per camera frame through the app's window.
- **The desktop app sends its camera.** On Linux (through the desktop's camera portal, which asks you first) and on
  Windows its camera button opens the preview with the choice of camera, and only "Turn on" sends, as in the browser:
  640x360 at 30 fps, encoded only while someone watches, the same steps down and pause when its viewers' links or the
  uplink fall short, each frame sent under the share's so the share and voice go first, on the TCP fallback only once
  the share's frames are out and, as in the browser, only while a ping through the socket shows no queue there (on
  Windows nothing else showed it). Its device is closed when it is turned off, on a refusal, when the relay ends it, on
  leaving or switching the room, on disconnect, when it is unplugged and when the window is closed to the tray (the
  call keeps running there; the camera is off when you come back); a camera slow to let go never holds up the leave
  or the move (it is said off after 2 s and closes when it can), and a chosen camera that is gone is said so in the
  preview instead of another one opening in its place. The picture is taken from the camera's own
  YUV without a round trip through RGB, a full-range camera's kept true. On the Linux test rig (a stand-in camera, a
  browser watching) the browser drew every picture at 30 fps, 640x360, over QUIC and over the TCP fallback, and the
  camera's encode took 4 % of one core. Also: the desktop app shows cameras over the TCP fallback too (their frames
  were dropped there). Not yet tried with a real webcam or on Windows hardware. On Windows the camera's Media
  Foundation is loaded only when a camera opens, so the app still starts on a Windows N edition without its Media
  Feature Pack, there without the camera button (not tried on an N edition). Cost: one software encode at 640x360
  while someone watches, and a small preview picture through the app's window while the camera is open.
- **The Android app shows cameras.** The cameras in your voice room appear on their people's tiles, decoded in the
  app's own WebView as its screen share is (a camera the WebView cannot show goes to the app's own decoder), each
  asked for only while its tile is on screen, nine at most; the app opens no camera of its own and asks for no camera
  permission. In the Android emulator one camera is drawn at its full 30 fps and four at 120 pictures a second of
  120. Cameras are also asked for only while the app is in front, on every app and in the browser: a phone in the
  background kept pulling the four cameras on its screen without drawing them, and their senders kept encoding for
  it; now they stop within a second and come back when the app does (so a camera's sender sees its count of watchers
  drop while a viewer's app is in the background, and the relay sees it too: docs/THREAT-MODEL.md). Not yet tried on
  a real phone. Cost: one WebCodecs decoder per camera watched.
- **Report a problem from the app.** Settings, About, "Report a problem…" (and the same link under the connect dialog,
  for when no server is reached, and in the bar over a watched share or the cameras, which covers Settings) makes one
  plain-text report on your device: the version and protocol, the system (Windows edition and build, an N edition
  named as such), processor, memory, graphics, WebView or browser, screens, which video codecs the window decodes,
  camera support, the call's figures when you are in one, the last performance check, the app's log of this run and
  the one before, the page's last warnings and errors, and on Windows the last week's crashes of VoIPC and its WebView
  (from the system's event log). Names, server addresses, host names, IP addresses, e-mail addresses and home folders
  are blanked before you see it. You read it, save it, and attach it to the GitHub issue the app opens with the
  version and system filled in; VoIPC sends nothing itself. A security problem goes to the private advisory page
  instead, as before. In the browser and every app. Tried on the Windows test machine, where it found no crash to list
  (the crash list is tested against the event log's format). Cost: none until it is opened.
- **The desktop app keeps a log file.** `logs/voipc.log` in VoIPC's settings folder (`%APPDATA%\VoIPC` on Windows,
  `~/.config/VoIPC` on Linux), the run before beside it as `voipc.previous.log`, 4 MiB each at most, so a report
  made after a crash still has what happened. It holds what VoIPC's own parts log at their usual level, only
  warnings of everything else, and nothing of the Signal library, whose lines name keys, on a filter `RUST_LOG`
  cannot widen; like the settings file beside it, it names the servers you use and your account (on Linux the
  folder is 0700 and its files 0600). A second VoIPC started while one runs leaves the files alone and keeps its own
  log in memory, and its report says so. The console's output is unchanged.
  Cost: one writer thread and up to 4,000 lines in memory; a line the writer cannot take at once is dropped and
  counted (the report says how many), so no part of the app ever waits on the disk.
- **A performance check: can this device watch a 1080p60 share with four camera tiles beside it?** Settings, About,
  "Performance check…" (also under the connect dialog; the desktop app on Windows and Linux, and the browser) takes
  about two minutes, needs no server and sends nothing. It encodes a test screen (1080p60) and a test camera (640x360
  at 30 fps) as a call does, then plays them in its own window: the share alone, then with four camera tiles beside
  it, twice, counting the pictures drawn. It passes when the tiles cost the share at most 1.1 fps, and says "not
  decided", with each reason, when the screen drew under 58 times a second, the window was hidden, or the share alone
  fell short. It also names the share encoder that opened (and why the ones before it did not), whether it keeps 60
  fps, what one camera costs of a CPU core, and, after "Test my camera", how many pictures a second your camera
  delivers. Save the result, or open a GitHub issue that is filled in to attach it to. It does not start during a
  call, stops the moment you join voice, and its pictures never reach a real share or tile. The desktop app plays them
  through the same path a watched share and camera tiles take in its window; the network, decryption and putting
  frames together are not part of it. The Windows app asks once, a while after it starts and never during a call,
  whether you would run it. Measured: in Chromium on the Linux test rig it passes (the tiles cost 0.2 and 0.7 fps in
  two runs); in the Linux desktop app the share encoder is NVENC at 1.8 ms a picture (95th percentile). The Linux
  app's window does not decode shares itself by default, so there the drawing step is skipped with the reason; with
  `WEBKIT_DISABLE_DMABUF_RENDERER=0`, WebKit's decoder failed on the test share on that rig, and the check says so.
  Cost: none until it is run; while it runs, one encoder, one decoder and the window's drawing for about two minutes,
  and about 4 MB of encoded test pictures in memory.

### Changed
- **The Windows app decodes a watched share and the camera tiles in its window.** The app hands each whole frame,
  still opened only on this device, to its WebView's own decoder (WebCodecs), as the Android app does, instead of
  decoding it, converting it, making a JPEG of it and sending that through as text. A share or camera the window
  cannot decode, or one its decoder fails on, goes back to the app's decoder and its JPEG pictures. On the Windows
  test machine (2 CPUs, no GPU) a 1080p60 share is drawn at 54.6 frames a second where the JPEG path drew 48.3 (three
  runs a side, alternated), for 89-95 % of one core instead of 111-116, and a frame is on screen 20-21 ms after it
  came whole instead of about 31. The share's pop-out draws the same way (it takes the share over from the main
  window), and the picture now waits for the share's sound there too (a share with sound: picture 111-113 ms after
  it came whole, as on Android). Camera tiles the window decodes give way to a share drawn behind as the app's own
  do (each draws only every second to fourth picture while the share falls behind; every picture is still decoded):
  four tiles beside the share cost it 6.3 fps there (47.8 against 54.1; 9.85 before they gave way), against 5.75 on
  the JPEG path (43.0 against 48.75), so on that machine a share beside cameras still draws worse than without them.
  The Android app's camera tiles give way the same way now. Linux keeps the JPEG path: WebKitGTK (2.54) aborts the
  whole page the moment a WebCodecs decoder is made while its DMA-BUF renderer is off, which the app turns off by
  default on Linux (the NVIDIA Wayland workaround); with the renderer on (`WEBKIT_DISABLE_DMABUF_RENDERER=0`) the
  window decodes, not yet measured against the JPEG path.
  The app's `share view:` log line says which path drew ("webview decoder" or "webview jpeg"), and a camera tile the
  window decodes now counts the pictures it drew and their size in the camera stats (they read 0 and 0x0).
  The window pulls the frames of all the camera tiles it decodes in one request instead of one per tile (with four
  tiles 58 requests a second instead of 120): on the Windows test machine that is about 12 % of one core less (101
  against 113 with four tiles beside a 1080p60 share). The share beside them draws the same as before (48.7 against
  54.0 without the tiles, in one session with the old build's 49.0 against 53.8): what the tiles cost it there is
  their decoding, not the requests.
  Cost: none new; the window's decoder does the work the app's did.

### Fixed
- **A setting changed just before quitting the desktop app is kept.** Settings (and the read marks the app hands over
  as it quits) are written 400 ms after a change, and the desktop app's quit did not wait for that: a toggle followed
  by the tray's Quit 26 ms later left the old value in the file on the Windows test machine. The quit now writes them
  first. In a browser, the page going hidden as its tab closes already did. Since 0.8.0.
- **A share the window's decoder gives back to the app's no longer shows a broken picture.** When the window's own
  decoder gave up on a watched share, the app's decoder took over from the next frame without asking for a keyframe,
  and one still holding an earlier watch of the same share decoded it against that watch's pictures: a broken picture
  until the sharer's next periodic keyframe (up to 30 s). The app now holds the picture and asks for a keyframe at
  once. Since 1.13 on Android; reachable on Windows now that it decodes in its window.
- **A share's picture waits for its sound by the clock of now.** The app's window placed where the share's sound plays
  on its own clock through the moment the window opened, so every clock adjustment since (time sync, a resume, a
  change by hand) moved that place: in a window open for days, as the Windows main window in the tray is, the
  picture could be held up to 120 ms behind its sound, or not held at all. Each answer of the app's mixer is now
  placed by the two clocks as they stand when it comes. Since 1.16 on Android; reachable on Windows now that it
  decodes in its window.
- **A new watch's stats show its own picture size.** Switching from one share to another the window also decodes, the
  share's stats showed the last share's picture size until the new one drew its first picture (up to 2 s). Since
  1.13 on Android; reachable on Windows now that it decodes in its window.
- **A guest's first connect on a busy computer has more time.** The desktop app's first Connect as a guest to a new
  self-signed server could end "Server closed connection during authentication": it made its keys and wrote the
  server's pin inside the 5 s the relay gives the first message, 3 s of them on a busy Windows PC. Now the keys are
  made before dialing and the pin file is written aside. Since 0.2.

### From 1.16.0, never released on its own

Written for 1.16.0 (protocol 28), which was never released: these changes come with 1.17.0.


Screen share quality: a share should look good, sound good and never stutter or lag, all inside the end-to-end
encryption (picture and sound are still plaintext only on the sharing and the watching device).

#### Changed
- **Text at the screen's own size is sharp again.** A share sent at its source's size went through a converter
  that still resampled it by up to 0.6 px, softening one-pixel strokes at the right of the picture; it now goes to
  the encoder 1:1 (bench: code-scroll 1080p VMAF 91.4 -> 96.5, colour chart 82.8 -> 96.1, same bitrate).
- **A desktop share without a hardware encoder sends text with 40-70 % fewer bits.** The software encoder no longer
  spends spare bitrate refining a picture nobody can see change: a code share at 1080p takes 1.3 Mbit/s instead of
  2.2, slides 0.26 instead of 0.80, the picture the same at 1080p. At 720p text comes out a little softer: luma
  0.2-0.6 dB lower on slides and the colour chart, VMAF within the bench's floor (96.0 -> 95.7).
- **A share's picture waits for its sound.** A sharer's sound and picture are now stamped on one clock (both apps
  say so to their viewers), and a viewer draws each frame no earlier than its sound leaves the mix, never holding
  the sound back. On the share bench the picture-to-sound offset (a run's median) stays
  within 15 ms on all six runs over a clean and a capped link (4.4-12.4 ms; before -4.7 to 19.4, one run past 15),
  the worst flash of a run comes 19-23 ms off on the clean link instead of 24-48, and the picture's cadence evens out
  there (step jitter 4.8-7.5 ms instead of 11.7-14.3). The cost is picture latency while a share's sound plays:
  12-28 ms more on a clean link, 9-35 ms on a capped one. A share without sound, or from an older app, plays as
  before. The Android app's viewer holds its picture the same way, to where its own mixer plays the share's sound,
  and so does the desktop app's where it decodes the share in its window (Windows, from 1.17); where it shows frames
  through its JPEG path (Linux), it does not wait for the sound yet.
- **A share's sound has its own volume.** It played at its sharer's voice volume, so turning a loud talker down
  turned their film down too. The share viewer's header now has a volume slider for the share's sound (0-200 %),
  which this device remembers; the sharer's voice keeps the volume set for them.
- **A share's sound holds up better on a lossy link.** Music and film sound runs in a mode of Opus that has no
  loss protection of its own, so every lost packet was a concealed gap. While a viewer reports loss (and for 30 s
  after), each packet now goes out a second time one frame later, and viewers drop the copies they no longer need.
  On the share bench's lossy row the concealed frames fall from 11.0-13.7 % to 6.0-9.7 % over a 25 s run, and to
  1.7-6.2 % once the copies run (the first seconds wait for a viewer's first report); clicks and dropouts are
  unchanged. The cost is the sound's 64 kbps once more per viewer while the copies run.
- **A share's sound is stereo.** A film's, a game's or music's left and right reached viewers folded into one
  channel. Both sharers now send both sides at 128 kbps, constant (every packet 320 bytes, silence included; the
  desktop app downmixes a 5.1 or 7.1 output to its two sides by the standard weights), and viewers in the browser
  and the desktop app play each side on its own side; a placed share's sound pans as a balance and no longer takes
  the muffling, the room or the effect of its place, as a voice does. On the share bench the left and right of the
  stereo test arrive 109 dB apart (before 0 dB). On the clean link clicks and dropouts stay as they were (one loud
  click in two of three runs, none before); on the lossy link the clicks counted stay in their range (6-18 in 25 s,
  before 15-16) but nearly all are loud (before about two in three), and two of three runs lose more sound to
  dropouts (1.6-1.7 s, before 0.4-1.3 s); whether that is the stereo sound or the bench scoring both sides as one is
  not known yet. It goes out in stereo only towards a relay on protocol 28 (every viewer there decodes it; an older
  browser viewer concealed a lost stereo frame about 15 dB too quiet); a desktop sharer on an older relay sends mono,
  as before. The cost is 64 kbps more per viewer. On a lossy uplink the stereo sound and its copies (about 100
  packets a second) are more than the link carries beside the video, and the browser kept what it could not send yet
  without a limit: the sound fell 1.5-3.7 s behind over a 25 s run, with the sharer's voice in the same queue. The
  browser sharer now leaves a packet of the share's sound out while four packets still wait to leave (the viewer
  conceals the gap), never the voice. On the share bench's lossy row (3 runs) the sound reaches the viewer 0.26-0.28 s
  after its capture at the median and 0.26-0.36 s at the run's end, by the pages' own stamps (by the envelope match
  the bench used for 1.15, 0.43-0.45 s against 1.15's 0.31 s in its one run); 9-12 % of its frames are concealed
  (before 9-14 %), with 16-20 clicks and 14-20 dropouts in 25 s (before 10-15 and 10-17; 18 and 14 in 1.15). While the
  sharer talks on such a link about half of the share's sound is left out (one run): the voice goes first, 0.27 s late
  at the 95th percentile as without the share's sound (0.21-0.29 s), but 0.17 s at the median instead of 0.12-0.14 and
  0.53 s at worst instead of 0.28-0.48, with 15 % of it lost in the viewer's mixer instead of 11-14 %.
- **A share's picture moves as evenly as it was captured.** Viewers in the browser and on Android used to draw each
  frame the moment it was decoded, so every bit of delay on the way showed as uneven motion. They now draw frames at
  the spacing the sharer captured them at, holding each a little (at most 120 ms, adapting to the link), and the
  desktop sharer stamps frames when they are captured. On the share bench's clean link the uneven steps between
  frames fall from 15-16 ms to 10-13 ms at 30 fps and from 9 ms to 5 ms at 60 fps; the picture is 5-16 ms later. On a
  busy capped link the hold leaves the link's own queue out (it covers how much later a frame comes than the frames
  around it, not how full the queue is), so a moving share there is no longer held up to 120 ms: latency p95
  306-335 ms, against 287-385 ms with the full hold and 309-329 ms without (278-287 ms in 1.15). It keeps part of
  its smoothing there (uneven steps 18-19 ms, 14-16 with the full hold, 21-25 without). The frames a short break in
  the link held back, which then come at once, are drawn as they come and no longer raise the hold: after the
  bench's 300 ms break a 30 fps share is on time again 18-52 ms after it, as in 1.15 (0.04 s in its one bench run). At
  60 fps the break held more frames than the relay lets a sharer have on their way at once (21), and a browser sharer
  lost the ones past that: the viewer waited for them, then for a keyframe. After a break in the link it now keeps them
  until the relay takes more (on a busy link, where acks still come, a frame past that is still dropped, as the link
  needs): none is lost, and the picture is on time 0.04-0.06 s after the break's frames arrive (0.10-0.29 s before).
  When they arrive is the sharer's QUIC sending them again, 0.13 s after the break in the three runs (0.02-0.13 s
  before), so on time 0.18-0.20 s after it (0.12-0.35 s before, 0.07-0.11 s in 1.15's two runs). Such a break on a
  moving share also makes some of the sharer's voice later than in 1.15: on that row 0.6-1.0 % of it reaches the viewer
  more than 60 ms late (0.3-0.6 % in 1.15) and at worst 0.20-0.30 s late (0.12-0.19 s), while less of it is lost on the
  way (0.4-0.5 %, 0.8 %): voice the break used to lose now comes late.
- **A share sends a keyframe only when a viewer needs one.** Both sharers forced one every 4 s, the largest thing a
  share sends: on a small link the picture stopped for a quarter second each time, and the sharer's voice arrived late
  behind it. The periodic one is now a 30 s safety net; viewers ask when they start watching, when they lose a frame
  and again each second while they wait, and the relay asks when it drops video. A watch starts with one keyframe
  instead of two or three. A still screen is no longer sent keyframe after keyframe, each coarser than the last: the
  desktop sharer sharpens it with a few small frames, and both sharers then send one small frame a second. On the
  share bench's capped link a text share no longer freezes (7 freezes over 200 ms in 25 s before), sends 1 keyframe
  instead of 9 and 45 % fewer bits, and the sharer's voice is late (over 60 ms) 2-3 times instead of 56-63; a still
  screen from the desktop app keeps VMAF 84-85 where it decayed to 50-76. A keyframe twice the size of the share's
  frames or more also no longer leaves in one burst: both sharers spread it over two of the link's round trips (at
  most 0.1 s), the frames behind it after it, voice never behind it (on the capped link voice stays on time: late
  0.2 %). The cost: with fewer bits on the quarter-bitrate level and at 720p, colour there is a little less exact
  (the colour chart's error at NVENC's
  quarter-bitrate 1080p level 0.30 -> 0.54 ΔE00, where a person notices about 1-2; chroma 0.2-0.8 dB lower on that
  level of a moving share and of NVENC's code and dragged-window rows, and 4.3-6.5 dB lower on NVENC's typed document
  there, which still scores 51.7-54.6 dB; one coloured text label 2-8 characters in 100 more often misread), while
  VMAF is the same or higher on every row the bench scores.
- **A desktop share keeps the shape of what you share, and starts at 1080p.** The desktop app bent every screen
  and window into the 16:9 box of its quality setting (a 16:10 screen came out 11 % too wide, an ultrawide 25 % too
  narrow) and scaled small windows up. It now sends the source in its own shape: as it is when it fits the setting's
  pixels (a 1080p or 1920x1200 screen, any smaller window), scaled down evenly when it is larger. The setting now
  starts at 1080p instead of 720p in the desktop app and the browser, so most screens go out at their own size; 720p
  and 480p stay as choices.
- **One viewer on a bad link no longer costs everybody else, nor the voice it hears.** Each frame a viewer lost asked
  the sharer for a keyframe, which every viewer was sent, up to one a second; and the relay kept up to half a
  megabyte of video queued for a viewer whose link could not carry the share, which filled that viewer's link and made
  the sharer's voice reach them seconds late. Now what a viewer's losses (its own asks, its join, the relay's drops
  for it) cost the share follows its link: while the link carries the share (a lossy one with room), one keyframe in
  2 s, and a drop the relay made for it is asked for again until its keyframe comes; while the link cannot carry the
  share (it shows a queue), one keyframe in 4 s, and while they keep coming one in 8, then 16. And while a viewer's
  path shows a queue, the relay hands its connection no more video than that path carries in two of its shortest
  round trips plus 20 ms (measured from the viewer's own acks), and keeps to that through a drop until the keyframe
  that ends it has arrived; the rest waits at the relay, where the viewer's voice does not queue behind it, and what
  cannot get through in time is dropped until the next keyframe. On the share bench (9 runs), a share watched by a
  clean viewer and one on a lossy link sends 3-10 keyframes in 25 s (18 in 22 s before), the clean viewer keeps 30
  frames a second at full size, and the lossy one is frozen at most 0.9-3.5 s at a time and draws 14-20 frames a
  second (with one gap for every link, 4 s doubling to 16 s: frozen up to 6.2-6.7 s, 9-18 frames a second); a viewer
  on a link far smaller than the share (1.5 Mbit/s, a 5.5 Mbit/s share; 10 runs) hears the sharer late (over 60 ms)
  3-6 % of the time instead of 24 %, loses none of the voice on the way instead of 5 % and at most 1.2 % in its mixer
  instead of 6-13 %, and the voice reaches it at worst 0.35-0.75 s late instead of 2.1 s; the other viewer is
  unchanged. The cost stays with the bad link: one whose link cannot carry the share sees a keyframe and what fits
  behind it, then waits for the next keyframe the sharer sends anyway (on the bench 17.6-19.1 s frozen in a 25 s run
  instead of 16.6-17.1 s; at most 30 s, the sharer's safety net); the lossy viewer of two hears the sharer late about
  as often as with the one gap (8.1-11.4 % of the time against 9.0-9.9 %) and loses no more of it. A share whose
  only viewer is on a lossy link sends it the keyframes it asks for (6 runs), 6-11 in 25 s instead of 2-3 (311-509
  kbps instead of 197-278 for a code share), and that viewer is no better off for them: frozen at most 3.2-5.7 s at a
  time (1.6-7.3 s with the one gap), its picture 0.25-2.4 s behind (0.23-2.8 s). Each viewer on a lossy link with
  room may cost the share one keyframe in 2 s, so two of them may cost it one a second, the share's own limit: with
  two viewers on lossy links and one clean (3 runs) the share sent 10-13 keyframes in 25 s (428-508 kbps for a code
  share), each lossy viewer was frozen at most 1.7-3.3 s at a time, and the clean one kept 30 frames a second (in
  one run the share stepped down a level for everybody 18 s in, where text keeps 30 frames a second).
- **A share on a link far too small for it still moves, and you choose what it gives up.** The quality ladder ended
  at a quarter of the share's bitrate; under that the share turned into a few keyframes a second. It now has two
  more steps, and the share dialog asks what you share: "Text & slides" (the default) keeps the picture sharp and
  shows fewer frames (down to 5 a second at 30), "Video & games" keeps the motion and shows a smaller picture (720p,
  then 540p, 360p at the bottom). On the lowest step both apps send a frame only when nothing of their own waits
  for the link, so the call's voice comes first: the browser when its pacer holds no frame, the desktop app when
  every frame it handed to the connection was acknowledged within its shortest round trip and 50 ms (the desktop
  app's half has unit tests only: no bench lane runs the desktop sharer). On the share bench, a link that drops from
  20 to 3 Mbit/s reaches the new steps in the run's last seconds, where it sends 10 small frames a second instead of
  2-5 keyframes; the choice is made on your device and is not sent anywhere.
- **A share over the TCP fallback holds the call's voice back less at its start.** Where UDP is blocked, voice and
  video share one TCP connection, and a share started one level below its quality and climbed while its frames were
  being held back for a full link. It now starts one level lower there, and no share climbs within 2 s of a frame
  held back. On the share bench's capped TCP link (6 runs) the sharer's voice is at most 261-362 ms late in the
  share's first 5 s instead of 413-446 ms (3 runs before this change), and at most 261-431 ms over the run instead of
  434-847; its 95th percentile (148-344 ms, before 254-667) and the picture's latency p95 (366-470 ms, before
  450-766) overlap what they were. That lower start climbs as soon as the link has carried it for 2 s with no frame
  lost or held back, and the next climb comes 5 s later, as a share's first climb from its start does; a loss right
  after that first climb steps it back at once, as after any climb. The cost: over TCP on a fast link a share spends
  its first 2 s one level lower (a text share at 15 frames a second) and reaches full quality 7.5 s after it starts
  instead of 5.5 s; on the share bench a code share draws 28.9 frames a second over the run instead of 30, a moving
  one 53-55 of 55-57.
- **One viewer's losses no longer lower the share's quality for everybody.** The browser sharer stepped its picture
  down on any one viewer's report of a lost frame, the desktop sharer when one of two viewers reported one, and both
  climbed back one level per 30 s. Now more than half of the viewers must report losses; a share's only viewer
  counts only while the relay sees that viewer's link full (it counts the viewers it dropped frames for or that are
  behind, protocol 28), and more than half of the viewers that full steps the share down by itself. A climb back is
  tried after 15 s, then 30 and 60 s while climbs keep failing. On the share bench, with one of two viewers on a
  lossy link, the share stays at full quality for the other (30 fps in each run, where it stepped down in each run
  before); the lossy viewer pays for its own link: 2-13 frames a second instead of 11-21, and longer freezes.
- **The desktop sharer's own preview no longer holds up its frames.** The preview of your share (scaled, compressed
  and handed to the window, about 4 ms at 1080p, on up to 10 frames a second) was made before each frame was
  encoded; it is now made after the frame went out.
- **A share's stats say what happened on your device.** A viewer's frame rate counted the frames that arrived, not
  the pictures drawn: on a lossy link it read 13-21 fps while 2-8 were drawn; it now counts the pictures drawn (on
  the share bench's lossy link the stats showed 1.8-7.5 fps where 1.9-7.6 were drawn). Beside it: the freezes of the
  last minute (a picture that stood over 0.2 s while newer frames came, or went missing on the way or at the relay)
  and the longest one (the bench's viewer whose link cannot carry the share: 2 freezes, the longest 18.0 and 18.6 s,
  as the bench measured them), and in the call's stats the share's sound lost and concealed; with the share popped
  out, the desktop app's stats show what the pop-out drew. The sharer sees the size, level and frame rate actually
  going out and its Text or Video choice, no longer the dialog's setting, and the desktop app no longer counts a
  frame skipped for lack of room as sent. "Copy diagnostics" in the call's stats copies the figures as text for
  support: no names, no addresses. All counted on the device; nothing new is sent.
- **A relay says what share video it drops, and why.** It counts the frames it drops itself, by share and by reason
  (over the sharer's budget; for a viewer or an edge's feed: no room, waited too long for its link, a full queue,
  behind, or the deltas after a drop until its keyframe): each minute in the Load tab's last-minute list and its `last
  minute` log line, and a share's whole when it ends (OPERATING.md 10b). An edge's `frames dropped` now counts the
  frames it dropped for its viewers, no longer the keyframes it asked for. Counts only, from the frames' cleartext
  headers.

#### Fixed
- **The desktop app on Windows no longer crashes as a share starts.** Any share, a window or a whole screen, closed
  the app in its first second: starting the share's sound freed the process loopback's parameters twice (heap
  corruption). Since 1.16.0-rc.1.
- **Voice no longer comes late while a browser share starts on a small upload** (1.16.0-rc.1, rc.2). Since 1.16.0-rc.1 the browser
  sharer spread every keyframe over two of its link's round trips, and Chromium's encoder makes keyframes on its
  own: 4-8 as a share starts, and runs of 8-9 the size of an ordinary frame on a busy picture. Held two round trips
  each, they piled up to a third of a second of the share and then left together, and the sharer found its upload
  full seconds late, so its quality stepped down late: on the CI's capped link (6 Mbit/s, 720p30) the viewer lost
  4-5 of the ~190 voice packets of the share's first 4 s in 3 of 12 runs (1.15: at most 2), and heard the sharer
  100-150 ms late behind each burst. Now only a keyframe at least twice the size of the share's recent frames is
  spread, on both sharers (the desktop app's encoder makes no keyframe it is not asked for); the others, and a
  share's first, leave as they come, as in 1.15. On that link, run locally: voice lost in those 4 s 0 or 1 in each
  of 10 runs (before: 0-5, over 2 in 2 of 8), and the quality's first step down after 0.7-1.4 s in 9 of them
  (before: 0.8-4.4 s).
- **A browser share no longer sends its sound while nobody watches.** It went out from the share's start, 64 kbps
  and 50 packets a second beside your voice on your upload, for the relay to throw away; now, as from the desktop
  app, only once someone watches.
- **A film shared from the desktop app on a 5.1 or 7.1 output keeps its dialogue.** The share's sound averaged
  every channel alike, so the dialogue (the centre channel) arrived 12.5 dB down on 5.1 (15 dB on 7.1), the LFE
  counted as much as the voices, and music on the front pair came out ~9.5 dB quieter than on a stereo output. The
  channels now count as in a standard stereo downmix (centre and surrounds at -3 dB, LFE left out), read from the
  output's own channel order on Linux. Stereo and mono outputs sound as before.
- **The relay can no longer tell from a share's sound what plays.** The share's sound was variable-bitrate: a
  silent stretch went out as 3-byte packets and every other packet's length followed what played. It is now
  constant-bitrate on both sharers, as voice is since 1.15 (Chromium, for music, noise, a quiet passage and silence:
  every packet 320 bytes in stereo over 701 packets, 160 in mono over 601, against 3 to 270 bytes before; the
  desktop app likewise, its silence included), and the Windows app keeps sending silence while nothing plays, where
  Windows hands over no sound at all; the cost is none (64 kbps either way). What the relay still sees there is
  when the sound stops (the packets pause for 60 ms, until the app notices, then catch up), and it can tell how long
  it stays quiet from their rhythm (silence goes out on the app's 20 ms timer, sound on the sound card's clock).
- **Viewers no longer hear the call come back through a Windows share's sound.** The desktop app on Windows
  recorded everything the computer played, VoIPC's own playback of the call included, so every viewer heard each
  speaker a second time, about 120-150 ms late. On Windows 10 (2004) and later the share's sound now leaves out
  VoIPC and everything it started; older Windows records as before. The browser asks Chromium to leave the page's
  own sound out of a shared screen's sound as well (Chromium on Windows and ChromeOS; on Linux it shares no system
  sound). The desktop app on Linux still records the default output, the call too: its share dialog now says so,
  and that giving VoIPC its own output device keeps the call out.
- **A share's sound no longer goes quiet when its video reaches the relay's limit, and a frame cut by that limit is
  dropped whole.** The relay let a sharer's video and the share's sound through one budget (about 12 Mbit/s): past
  it, the sound was cut with the video, and the budget refilling mid-frame let the rest of a broken frame out to
  every viewer. The sound now has a budget of its own, a frame over the limit is dropped from its first refused
  piece on (the relay asks for one keyframe), and a piece no frame has is dropped. No share on the bench comes near
  the limit, so nothing changes there; it guards a browser encoder that overshoots its rate.
- **A share no longer stutters when its frames arrive out of order.** Frames that overtook each other on the way
  (QUIC hands each frame's stream over in its own time) used to count as lost: the viewer froze until a keyframe and
  told the sharer to lower its quality. Viewers now put frames back in order and wait a moment for a late one. A
  viewer's decoder also takes a burst of frames whole instead of dropping it. On the share bench, a 30 fps text share
  now draws 30 fps on the capped link instead of 15.7 (with the keyframe change above, which took away the rest of
  its freezes), and 30 fps instead of 16 with jitter alone or with 100 ms of delay.
- **Sharing from the desktop app on an NVIDIA GPU no longer crashes the app when the share changes quality.** The old
  encoder is now closed before the new one opens. If the new one will not open, the share moves to the next encoder,
  at worst the CPU's for the rest of that share, instead of ending.
- **A browser share whose video encoder keeps failing tries the next one before it gives up.** After three failures
  in a row the share ended; it now falls to the next encoder the browser offers for the same codec (H.264 High to
  H.264 Main), and ends only when none is left. Viewers keep watching: the codec they were told stays the same.
- **A browser share no longer drops a frame of about 317 KB silently.** The size limit counted a 17-byte packet header
  where the wire has 21, so such a frame failed to encrypt and viewers kept a broken picture until the next keyframe.
  The limit now matches the wire, and a frame that cannot be encrypted asks for a keyframe like any other lost frame.
- **A relay can no longer have a browser viewer draw a broken picture after a lost frame.** After a loss the viewer
  shows nothing its decoder made before the next keyframe; which pictures came before it was read from the sharer's
  timestamp in the frame's header, which is not encrypted, so a relay that lowered a keyframe's timestamp had a
  picture decoded on the broken chain drawn (garbled pieces of the share). The viewer now goes by the order it
  decoded the frames in, as the app's viewer already did. Since 1.13.
- **A browser's page load or file download no longer breaks off at its connection's 30 s mark.** The relay ends each
  of a browser's page connections after 30 s and lets what is in flight finish, but then dropped the connection with
  the browser's last frames unread, and the system answered that with a reset that threw away the response's tail
  still on its way. A load that crossed the 30 s mark lost its 2.4 MB wasm (the CI's UI lane, twice in a row: the page
  never connected), and a file download over the browser's connection could break off the same way. The relay now
  closes the connection and reads until the browser closes too (5 s at most). Since 0.11.0.

#### Testing
- CI runs a picture gate on every change: four small rows of the share's offline picture bench (code scrolling, a
  16:10 chart that keeps its shape, slides at the lowest rung, motion) through the desktop sharer's frame path on
  libx264, scored with VMAF, PSNR and SSIM against a baseline in the repository
  ([tools/share-bench/picture_gate.json](tools/share-bench/picture_gate.json)). It fails 1.5 VMAF (3 at the 5th
  percentile), 0.5 dB PSNR or 0.005 SSIM below the worst of 5 measured runs, on 15 % more bits, or on one keyframe
  more (the runs' spread was at most 0.5 VMAF; 2 or 8 CPUs instead of the runner's 4 stay inside the margins).
  1.15's periodic keyframe, a stretched 16:10 screen and a 40 % rate cut each turned it red. About 2 minutes.
- CI's capped-link lane (6 Mbit/s) now also fails when the viewer's picture freezes or lags far past what 1.16 does
  there: it may stand still at most 2.5 s at a time and freeze at most 20 times, and be at most 0.75 s behind the
  sharer's capture at the median and 1.5 s at the 95th percentile. In 5 runs as CI runs it, 1.16 froze 1-2 times for
  at most 0.31 s and was 123-129 ms behind at the median, 284-468 ms at the 95th percentile. It guards against gross
  breakage (seconds of freeze or lag), not against losing what 1.16 gained there: 1.15 would pass it too.
- A test replays four seconds of a share whose frames come late (a round trip behind the frames after them) or
  interleaved, as QUIC hands frame streams over, through the viewers' reorder window driven as both viewers drive
  it: every frame must be shown, in order, with no false gap. It fails on a window that never waits, on one that
  waits 50 ms, and on one that never gives a lost frame up.

### From 1.15.0, never released on its own

Written for 1.15.0 (protocol 27), which was never released: these changes come with 1.17.0.


Voice quality: calls should sound good, never crack, filter noise well and keep voices clear, all inside the end-to-end
encryption (audio is still plaintext only on the talking and the listening device).

#### Added
- **Voice rides out bursts of packet loss.** When the server reports that your voice, or a listener's connection, is
  losing packets, the desktop and Android apps add deep redundancy (DRED) to your voice, and a listener on the desktop
  or Android app rebuilds up to a fifth of a second of lost speech from the next packet instead of guessing it. On the
  voice bench's bursty network that is +0.21 PESQ and a third fewer dropouts. It costs 32 kbps more while it is on and
  switches off 10 s after the last report of loss; voice packets keep one of two fixed sizes. Browser listeners keep
  their single-loss repair on such voice. Servers before 1.15 send no such reports, and voice there stays as before.
- **The voice panel shows how much of your own voice is lost on the way to the server** (↑ x %), as the server counts
  it. Servers before 1.15 do not count it, and nothing is shown there.
- **The server tells each talker once a second how much of its voice it lost**, how many other members its channel has
  and how many of them lose voice (counts only, never who; in a channel a game routes, never who is within range).
- **Android calls go to your headset**: wired, USB, Bluetooth earbuds (classic or LE Audio) or a hearing aid take the
  call when connected, and plugging in or unplugging moves it live. Without a headset the call stays on the loudspeaker,
  and your speaker/earpiece choice is now remembered. Other apps' music gets quieter during a call instead of playing at
  full volume; an answered phone call mutes VoIPC, which stays muted until you unmute. Long screen-off calls keep their
  wake lock past 30 minutes. Android 12 and newer ask once for the "Nearby devices" permission when Bluetooth earbuds are
  connected.

- **Call statistics**: click the ping in the voice panel to see this call's jitter-buffer depth, how much lost voice
  was rebuilt (FEC, DRED) or concealed, playback gaps and, from a 1.15 server, your own voice's uplink loss and how many
  listeners have a lossy line. Everything is counted on your device; nothing new is sent.
#### Changed
- **Every desktop and Android build carries the same Opus library: libopus 1.6.1, pinned and built in.** Before, the
  releases compiled a 2019-2020 copy bundled with the Rust bindings, and a Linux developer build used whatever the
  system had. The source is xiph's release tarball, checked against its SHA-256 before anything in it is built
  ([third_party/audiopus_sys](third_party/audiopus_sys)), the same on Linux, Windows, Android and in CI, with no
  download at build time. It is built with deep PLC and DRED, which later voice work uses; both are off for now.
  On the voice bench, the shipped apps gain 0.04-0.12 PESQ-WB on clean and lossy links, and the codec alone goes
  from 4.27 to 4.47. Windows builds now get libopus' SSE4.1 and AVX2 paths too. The apps grow by about 2 MB.
- **Voice goes out at a constant 48 kbps, with no silence suppression**, from the desktop and Android apps and the
  browser. Every voice packet has the same size, so the relay, or anyone who sees the traffic, can no longer tell
  speech from pause or recognise a replayed sentence by packet sizes, and quiet word endings are no longer replaced
  by comfort noise. Error correction is tuned for 5 % loss, which the voice bench picked over 15 %. Push-to-talk and
  open-microphone speech gains 0.06-0.13 PESQ-WB on the bench. An open microphone that stays silent now uses about
  83 instead of 36 kbps per listener.
- **Echo cancellation holds for the whole call when the microphone and the speakers are separate devices** (a USB or
  webcam microphone with onboard speakers or a monitor). Their clocks run slightly apart; the canceller now measures
  that and follows it. Before, it let the echo through within the first minute and lost it for good after a quarter
  of an hour. A laptop's own microphone and speakers keep working exactly as before. The canceller also starts afresh
  when the microphone recovers from a device error or the output device changes. Once it has settled it models twice
  as much of the room, so your voice is cut less while both sides talk at once. It keeps the full band up to 20 kHz
  and needs a fifth less CPU.
- **Clearer speech on lossy links**: while packets are being lost, listeners keep one more frame (20 ms) of
  look-ahead so error correction arrives in time, and only then. After a stall the stream resumes on live speech
  instead of up to 160 ms behind it. In the browser, the jitter cushion deepens by one frame when frames arrive too
  late on a running stream, and any extra latency a stall left behind shrinks again once the link has been calm for
  ten seconds.
- **The connection bars show what you hear**: they turn yellow or red when voice had to be patched over, not when a
  lost packet was rebuilt from the next one, so 3 % of scattered loss no longer reads red. The loss figure beside them
  is the network's, and screen-share audio no longer counts.
- **Push-to-talk keeps the microphone ready while you are in a voice channel** (desktop; in the browser from your
  first press): the first syllable of every press goes out, noise suppression and echo cancellation are already settled
  when you press, and a quick release no longer cuts the end of your last word. Only what was captured while the key was
  down is sent, decided by when the microphone captured it. Muting turns the microphone off completely (the system's
  microphone indicator goes off), and so does deafening between presses. Changing the microphone during a call switches
  to it at once, and on Android a microphone that drops right after it starts comes back at once instead of after a
  second.
- **Voice playback no longer waits on the rest of the app**: the mixer that feeds your speakers runs on its own
  high-priority thread, keeps the call going while a new output device opens, and never makes incoming voice wait behind
  it. Output devices with very large buffers no longer crack for the first second after you join or switch devices. A
  microphone on the second input of an audio interface, or an array microphone whose first element is dead, is now heard
  at its full level; a louder instrument, line or loopback on a later input never takes the call from your microphone.

- **Voice activation no longer clips the start of words**: the two frames from just before the gate opens are sent
  with it, and the gate opens on softer speech (on the desktop the default threshold is -50 dB with noise suppression
  on and 1.14's -40 dB with it off; a threshold you set is kept). On the voice bench, voice-activated speech gains
  0.27 PESQ-WB and its dropouts go from 4 to 0; it reaches listeners 20 ms later. With the radio effect the squelch
  still plays once per transmission.
- **A quiet microphone is raised to a normal level automatically** (desktop): on the bench, a quiet microphone in
  voice-activated mode goes from 14 dropouts to 1 and gains about 0.5 PESQ-WB; in a noisy room it also lifts a little
  of the noise left between words. The input-gain slider now acts after echo cancellation with a limiter behind it, so a
  high setting no longer clips (+0.54 PESQ-WB at four times the gain), and moving it while talking no longer clicks; the
  browser's input gain and volume move without clicks too. Pauses between phrases are turned down gently after noise
  suppression. The microphone test shows the level the voice gate judges and whether you would be sending.
#### Fixed
- **Voices no longer click where they stop or start** (desktop and Android, as the browser already did): a voice cut
  mid-word fades out over 2 ms and fades back in; the speaker output fades into and out of a playback hole, fades its
  first sound in when it opens, and fades out on an output-device switch. A hole on a 10 ms device is now reported in
  the "playback underruns" log line.
- **The end of a phrase survives loss**: it now says where the next phrase starts and is sent three times; listeners
  ignore late or repeated copies, play a phrase's last frames even when the end overtook them, and never replay an old
  phrase's tail in front of the next one. 1.14 apps and relays read it as before.
- **No more old speech after a stalled connection** (a Wi-Fi roam, a mobile handover): the desktop and Android apps
  keep at most a few hundred milliseconds of unsent voice, and the TCP fallback drops voice that waited more than
  200 ms, so listeners no longer hear a second of old speech followed by a jump.
- **Noise suppression no longer slows down tenfold on a muted or silent microphone.**
- **Browser calls get their sound back** when the browser stops it (another app takes the audio, a Bluetooth headset
  reconnects, a phone browser goes to the background, or a reload rejoins the call before any click). If the browser
  waits for a click, a bar at the top says so and one click turns the sound back on. A chosen speaker that is unplugged
  gives way to the default with a note and is used again when plugged back in; a microphone that was missing when you
  started talking is used as soon as it is back.
- **Android**: a microphone that opens at another sample rate (a Bluetooth headset) is converted instead of playing at
  the wrong pitch, and muting for a phone call can no longer be undone by a tap at the same moment.

#### Testing
- CI runs the voice bench's synthetic rows (virtual time, no downloads) and fails on any new underrun, concealment,
  jitter-depth or packet-size regression the bench counts. It does not count clicks or clipped word starts yet.

#### From 1.14.1, never released on its own

Written for 1.14.1 (protocol 26), which never had a final release: these changes come with 1.15.0.

#### Changed
- **One FFmpeg for every desktop build: BtbN's `gpl-shared` FFmpeg 9.1**, from the 2026-11-30 month-end autobuild,
  checked against its SHA-256 ([tools/tasks/ffmpeg.mjs](tools/tasks/ffmpeg.mjs)), the same here, in CI and in the
  releases. The Windows installer moves from FFmpeg 8.1 to 9.1. The AppImage carried Ubuntu 24.04's FFmpeg 6.1 and
  now carries this build; the `.deb` carries it in `/usr/lib/voipc` instead of depending on `libavcodec60` and its
  siblings. A Linux build no longer compiles against the system's FFmpeg, so a distribution update cannot break
  `npm run build` while CI stays green, as Arch's FFmpeg 9.1 did on 2026-11-30. `npm run ffmpeg` fetches the pin;
  `FFMPEG_DIR` still builds against another tree. Only the FFmpeg libraries the app loads ship: libavcodec, libavutil,
  libswscale and libswresample, and on Windows libavformat, whose import the linker keeps. No filters or device inputs
  are linked; on Linux no demuxer is loaded either.
- **Dependencies on their newest versions that are at least a week old**: every crate and npm package within the
  range it is declared with, among them Tauri 2.12.7 (from 2.12.3). A release younger than a week waits for the next
  update (`registry.global-min-publish-age`, `npm --before`); one that came with 1.14.0 stays. New majors: rand 0.10
  in the app and the relay (the same thread generator, ChaCha12 seeded from the system), base64 0.23 (without its new
  `unsafe` SIMD engines), ashpd 0.14 (the Wayland screen-share portal), evdev 0.13 (Linux push-to-talk), rfd 0.18
  (file dialogs), dirs 7, qrcode 0.15, serde-reflection 0.7, webpki-roots 1 in the app and windows 0.62. rand 0.8,
  zbus 4 and windows 0.58 left the build. The browser's Opus decoder, rusty-opus, is 1.2.1 (from 1.0.2), fuzzed as
  it ships (`opus_decode`: 5.9 million inputs in 30 minutes, no crash).
- **The desktop audio libraries on new majors**: cpal 0.18 (from 0.15), ringbuf 0.6, rodio 0.23 (notification sounds)
  and the echo canceller sonora 0.3, which brings WebRTC's current fixes (among them AEC3's render buffer on an
  underrun) and no longer allocates while it runs. A device keeps the name it had, so a saved microphone or speaker is
  still found: the ALSA PCM name on Linux, the endpoint's name on Windows. A device whose default is a 24- or 32-bit
  integer format now opens in 16-bit or float where it offers one; cpal 0.18 ranks the widest integer first, which
  VoIPC does not read. On Linux the device lists also show ALSA's raw devices (`hw:`, `plughw:`), since cpal no
  longer opens every device to list it; ALSA's `null`, `oss` and `usbstream` entries stay out. Android's audio
  (Oboe) is unchanged.
- **The front end builds with Vite 8** (Rolldown, from Vite 6), vite-plugin-svelte 7, TypeScript 6 and svelte-check
  4.7.8, still at 0 errors and 0 warnings. TypeScript 7 waits for svelte-check, which takes 5 and 6 only. Bundles are
  minified by Vite's own minifier (Oxc); a browser build without `VOIPC_SELFTEST=1` still carries none of the
  self-test.

#### Fixed
- **The AppImage shares with VAAPI on Arch, Fedora and other distributions besides Ubuntu.** It carried Ubuntu
  24.04's libva 2.20, which finds drivers only in Ubuntu's path and loads none newer than it, so it shared with x264
  there (1.14.0's Known list). The new FFmpeg opens the host's libva at runtime, and the AppImage no longer carries
  one, so VAAPI uses the distribution's own driver.
- **A device whose clock is more than 10 minutes slow is told so in a voice room.** Under the group key it refuses
  every key header dated ahead of its clock (rule 7), so it hears nobody and nobody hears it; a text channel told it
  once a post came late, but a voice room has no post, and the app sat in "Voice connected" saying nothing. The room
  now shows "This device's clock is N min behind the server's", once a connection. Seen on a Windows machine whose
  clock was half an hour behind; in 1.14.0 too.
- **In the browser, a setting chosen in one tab is no longer undone by another tab of the same site.** All tabs share
  one stored copy, and each wrote its whole view of it on every save. A background tab saves read marks every 15 s,
  so its old view of the rest went over a theme, layout or volume just chosen in another tab. A save now writes only
  what its own tab changed onto the stored copy. In 1.14.0 too.

## [1.14.0] - 2026-12-01

Protocol 26: a 1.14 relay admits only 1.14 apps, so update the apps first. A 1.14 app still talks to older relays,
down to 1.0. 1.12.1 and 1.13.0 (protocol 24) were never released: their changes come with 1.14.0, listed at the end of
this section (protocol 25 was a step on the way here and never shipped either). Bugs found and fixed during 1.14's
own development, which no release carried, are not listed. Media edges speak a version of their own (pool 1): update a
relay before its edges. Two database migrations (`0013_group_keys.sql`, and `0014_group_keys_restart.sql` after rc.1),
and l4f-accounts 0.15.
**Text channels and voice rooms move to a group epoch key, which weakens several security claims** (Security, below).
No outside cryptographer has reviewed it.

### Security
- **Channel keys come from a group epoch key now, and some promises are weaker for it** (`group_key`, on by default;
  [GROUP-KEY.md](docs/GROUP-KEY.md) §6, [THREAT-MODEL.md](docs/THREAT-MODEL.md)). These are for one GitHub security
  advisory. A relay with `group_key = false` keeps 1.12's paths, and their promises:
  - **A stolen device reads recorded live text back to the last seat-key rotation**, not the last hour. A channel's keys
    reach its members through seat keys each account keeps in its vault, made anew every 30 days and at a password
    change, a recovery-key reset and a removed device. The vault's own key never changes, though: whoever once held it
    (a remembered device, a thief, someone who had the password) reads each later rotation wherever it gets the relay's
    copy of the vault. A password change signs it out, and does not change that key (accepted for 1.14, owner
    2026-11-22; a recovery slot that lets it change is planned).
  - **A held key lasts until the next epoch**: at most 5 minutes (one in the smallest channels) under an honest relay,
    up to twice that while people keep joining, and up to 70 minutes under a hostile one, in a channel of any size. On
    the live path a writer ended its own chain by age, which no relay could stretch, so small channels lose most.
  - **Writers no longer name each new reader themselves.** In a gated channel the signed headers name every new reader
    to each writer seated before them: before that writer's next post under an honest relay, and before its first post
    in a later epoch (70 minutes at most) under a hostile one, with no name skipped. A member who only reads is not shown
    them, and in an open channel nobody is named. A relay can also give up to 256 accounts of its choice, each time it
    asks a keyholder to seat people, the keys of the epochs opened within about 10 minutes of that ask, with no header
    naming them. The keyholder device that seated them warns, unless the relay keeps that device on a branch of its own
    past a later epoch, or walks it back in an open channel, or shows it a new generation, which every member sees as
    made anew (accepted for 1.14, owner 2026-11-22; a key per join is planned).
  - **An account that only goes offline stays seated** until it leaves, rotates its keys at its next sign-in, or 90 days
    pass unused, and a relay that keeps feeding it the epochs lets it read them all when it is back. A new start of a
    channel's keys seats it again only within 120 days of its keys, so its seat ends at most 210 days after its last
    sign-in. A guest's seat ends with its connection.
  - **A new party holds each channel's keys**: the keyholders, named in the member list, whose online times show. Like
    any member a keyholder reads what the channel carries and can give its keys away. If a keyholder's seed leaks, a
    quantum computer with the recordings opens the rows under it: about 31 days of them at most in a text channel,
    whatever the relay does, since keyholders end a new seed's roll a day after it starts. A desktop's keyholder pair
    lives in `gk_local.bin` beside its settings, readable by your user only and not encrypted. With *Help hold keys* on
    (the default, guests included), a browser tells the relay when its page is hidden or shown, and the offers tell
    desktops from phones.
  - **Whoever holds an account's identity key can, with the relay, add a keyholder of its own unseen**: the other
    keyholders refuse its keys, but members take them, and no device warns. Whoever holds that key is the account, and
    admins and the relay are trusted to keep a channel going (owner, 2026-11-22). A removed desktop whose account has
    another keyholder still holds that key.
  - **Newcomers read up to 5 minutes back** (60 s in the smallest channels) under an honest relay, up to twice that
    while people keep joining, and up to 70 minutes under a hostile one, where the live path gave about 60 s.
  - **Where only browsers and guests hold a channel's keys, a hostile relay can have them made anew at once**, by
    dropping their connections (the fast new start, below), and again within seconds through a hand-over: no faster than
    it could already, by asking any volunteer to start the channel's keys anew. It reads and forges nothing by it, and a
    channel with a desktop keyholder keeps the hour.
  - **In an anonymous room** everyone is seated by their connection, so a writer's key there is taken on trust as a
    guest's is; the signed headers still name each keyholder's account, which the app does not show.
  - Stronger: kept copies under the group key need Kyber1024 as well as X25519 to open, their chain starts and the
    rows a sharer gives newcomers included (owner, 2026-11-21: the final review found both still X25519 only), through
    the account's kept keys, a new vault item (`item.kept`); copies from before the switch, and a voice room's kept chat,
    stay X25519 only. Pairing a new device hands the vault key over sealed to its Kyber1024 key as well; an account that
    paired a device with an earlier app sent that key under X25519 alone, and since it never changes, that account's
    vault stays open to a quantum computer holding the recording. Writers no longer upload a session start for each
    reader; two voice senders never share a media key and nonce, whatever ids are handed out; a desktop or phone app
    refuses a channel's keys rolled back below what it saw.
- **No outside cryptographer has reviewed the group key** (owner, 2026-11-17). It had adversarial reviews of our own
  while it was built, and one more before the release (2026-11-21) worked through GROUP-KEY.md §7 against the code:
  of its 50 findings, 29 were confirmed (7 high), and each is fixed below or decided by the owner. §7 gives its answers.
  Six deep dives by a stronger model followed (2026-11-27): a hostile relay, liveness, kept history, restarts, the
  browser share's uplink watch and the microphone. Each finding came with a failing test, and each is fixed below.
- **What that review found, fixed in 1.14.** Each fix has tests of its own (GROUP-KEY.md §7 names them).
  - A member took a channel's keys from whichever keyholder the relay named, and a relay seating a member of its own
    could make others keep a key it chose. Members now take keys only from a keyholder of the signed set, and
    keyholders seal keys only to keys whose owner's identity signed them, a seat's whole X25519 key included (a relay
    could grind a key to match an 8-byte tag).
  - A keyholder took another keyholder's keyring change from whoever the relay named; it now checks who made it
    against the signed headers, also after a reconnect. A device sees its own keyholder entry swapped by someone else
    also on a walk, after a restart and during its own key change. A replaced desktop pair is not promoted again by a
    keyholder that has seen its successor.
  - In a gated channel a relay could have a device promoted to keyholder whose account was seated nowhere, so no
    writer was shown its name. A keyholder now checks that the candidate's account holds a seat.
  - A writer counted a reader as gone on a removal from another branch, or one the relay made up. Removals now count
    only where the signed names hash of the head carries them.
  - A keyholder device that seated people the server then did not list was not told when the relay walked it past
    onto another branch, or when the channel went from its list. It is now, but for the cases above.
  - For a minute after a new epoch opened, a member that had only read the one before could still start writing under
    it, on a chain whoever just left could open. That is now refused, and the app posts again under the new epoch.
  - A relay could hold a text channel's seed roll open for good. Keyholders now end it a day after it starts, whatever
    the relay says, and roll a 30-day seed; a member still on the old seed gets the new one by the relay's pages, and
    reads no new epoch until then (accepted, owner 2026-11-22).
  - A thief with one session could publish seat keys at the top counter and lock the account out of channel text. The
    relay now takes a counter at most 4 above the account's and tells the app its keys are behind; the app warns, asks
    for a password change, and goes above them.
  - A new start of a channel's keys seated again accounts gone longer than the seat expiry; now only within 120 days.
    Memory-only channels never expired a seat that only went offline; now after 90 days.
  - After a relay restart, a stored channel asked no refresh, so newcomers read its epoch from however far back. It does
    now, a keyholder declines to seat a newcomer into an epoch older than 70 minutes, and a refresh a whole period late
    goes before a join.
  - A long-lived channel could outgrow what a member walks, locking newcomers out; its keys now start anew first. A
    removed keyholder could force a new start every hour by a proof of a restore; that proof now counts only from the
    current keyholders, and one from a keyholder the restored database does not know warns the admins, where it was
    dropped unseen.
  - A relay that started 8 new generations of a channel's keys within 10 minutes could roll a desktop or phone app back
    into one it took before. The app now refuses each of the last 64 it took since it began following the channel.
  - In a voice room where nobody writes, the warning that someone who left may still hear never came; every member is
    now told each exit. A new start of a channel's keys met on a walk is now told as made anew, and a writer's hold for
    an exit it left behind ends.
  - Seat keys dated ahead switched the counter check off; they now count from when they were met.
  - After a recovery-key reset an app could hand its channels the seat keys from before the rotation the reset asks
    for. It now rotates them first; that a reset asks for one is still held in memory only (Known, below).
- **What the deep dives found in the group key, fixed in 1.14.** Each fix has a test that failed before it.
  - A relay could get a swapped identity key past a pinned writer by withholding the vault's group-key pages. A pin
    with no time on those pages counted from "now", so a new device took every header of the last minutes as "pinned
    since, unknown before" and showed it with no warning. A pin with no time now counts from before any header; only a
    pin that changed is timed when it changed.
  - Withholding those pages also took the seat-key counters a device had met, so it no longer refused that account's
    older seat keys at its fold or in a keyholder entry. Each signed-in device now keeps the counters it checked or
    raised itself: the desktop and Android apps in `gk_local.bin`, a browser in IndexedDB, sealed under the key its
    remembered devices are, per relay and account. Forgetting the device forgets them. (A device that kept none: Known,
    below.)
  - A seat-key counter a device had checked through its account's group-key pages could later be moved to a later
    time. This happened when the relay withheld those pages and showed the same rotation again, and an old seat in a
    header made in between then passed. For one counter, a device now keeps the earliest time it checked or met,
    whatever raised it; that also holds when a browser's copy kept apart comes in.
  - Another device of the account could move a floor this device had checked. The vault floor replaced a desktop's own
    floor and names floor when it was higher, so a fresh device that took a removed keyholder's fork, or a generation
    the desktop had left, carried the desktop there, and past names nobody had folded. A device that holds a floor of
    its own now keeps it; the vault floor stands in only where it holds none (GROUP-KEY.md §5.7).
  - A gate turned off and on again hid whoever was seated meanwhile from writers that were away, and a member that took
    no header while it was off could no longer post. The names hash now starts again where the gate came back on, and
    a writer whose gated names are older than that is told the channel was open to readers who are not listed.
  - A channel the relay moved to another group id started anew with nobody told. The first generation a device takes
    in a channel it followed under another id is now told as made anew by its signer; desktops and phones remember each
    channel's id across restarts (`gk_local.bin` version 2, which reads version 1). A channel whose history was turned
    off was announced as made anew at every relay start after that. Its stored id stayed the id the channel was
    followed under, so each new memory id looked like a move. The device now keeps the memory id in its place, and one
    memory id after another is no move; a move back to a new stored id is still told, naming who made the keys anew. A
    channel that was only ever a memory channel on a device and gets a stored id after a relay start (history turned
    on, or the accounts database attached) is a real move to new keys: the device says once that the keys were made
    anew, and does not start from the account's vault floor for the new id.
  - A relay could show a post under someone who did not write it. It could label a guest's post (or anyone's in an
    anonymous room) with an account. The post then showed under that account, and its edits and deletes acted on that
    account's messages in your view, though no key of that account had signed it. A post handed to you under your own
    user id showed as your own. A writer's key for your own account, signed by another key, was taken and pinned in
    the vault as your account's, after which your devices refused each other's posts. Now a connection's post that
    names an account is refused (an honest relay never sends one, not even in an anonymous room). So is any post under
    your own user id. Your own account is checked against your own identity and never pinned, and a wrong pin an
    earlier release candidate saved for it counts for nothing.
  - Kept history: after a seat-key rotation the relay answered a past read with the seat welcome, which only the
    deleted keys open; it now answers with the row beside it. An account seated while none of its devices was online
    (every account that keeps a channel's history, at every new start) was locked out once its bucket was re-keyed,
    for up to 30 days, and lost the posts of a seed that came and went while it was away: the relay now gives such a
    seat a seed welcome at once, keeps an unopened one while kept posts under that seed are stored, and seats the
    account again when it comes back. A rotation left unfinished on its device lost everything kept before it once the
    next sign-in came 7 days later: the old keys now go only after that sign-in's kept reads (5 minutes at most). A
    kept copy filed just after the next opening could land under an epoch whose opening header the sweep had taken.
  - A desktop that came back after a keyholder change could lose what was kept while it was away. Its sign-in's kept
    reads went out with the keyholder header of its local floor. That header no longer reached an epoch whose
    keyholder set had changed meanwhile, so a read that only an anchor lets count (a seed welcome) was given up for the
    run. At a sign-in that rotates the seat keys first, it was lost for good. Such a read now waits up to 20 s for the
    live answer's anchor, as one sent with no anchor does.
  - After `db new-incarnation`, or the group key switched off and on, no stored channel got a key again: the store
    refused every Genesis over the old row. One failed read while a channel's keys loaded was taken for "start a new
    generation", and a commit the database applied but answered with an error left the relay one head behind for good.
    All three are fixed, the last with a limit: the relay reads the head again for about 2 s to tell whether the commit
    landed, so a database outage longer than that, which also loses the commit's answer, still leaves the relay a head
    behind until it restarts (Known).
  - Seated members could not post once the epoch was 70 minutes old after every keyholder had gone: the relay now asks
    the new start as the epoch nears that age. A keyholder that declines every due (its clock more than 5 minutes off,
    a browser past 10,000 seats) no longer counts as online, and a candidate the keyholders refuse no longer holds up
    every join, exit and refresh of its channel. An exits opening that must re-key every version gets 60 s, not 4 s.
    A device whose clock is more than 10 minutes off is told so, where it was told only "keys late".
  - A new start left exit rows in the database that later removed a member seated again, after which a restart could
    leave the channel unable to open an epoch; seats are now removed by what each commit removed, and an exit whose
    write failed is written again. A restart right after a keyholder change no longer forgets the new keyholder's pair,
    and the removal of a banned, reset or removed device's keyholder entry outlives one. Leaving a channel's kept
    history, a kick, a gate unseat and a removed device are written down before they take effect, so a relay that
    stops in between still carries them out at the channel's next start; it also exits the seats of banned accounts
    and of seat keys no longer current then, asks again the eager seats that were on their way, and starts anew a
    channel whose group id came back to its stored one, as a running relay does. The hour a channel waits for its keyholders before a new
    start counts their absence before a restart, but not the relay's own downtime: after a start it ends no sooner
    than 10 minutes later, so keyholders that were online at the stop can come back first (OPERATING.md §3).
- **A relay could show you a post you had already read**, and an old edit or reaction with it. On a relay with
  `group_key = false` (or one from before 1.14) it had to hold back a key and hand it over late: with a made-up key
  request (five keys before, one during 1.14's development), by naming the writer's account under another id, or after
  a reconnect. Under the group key it only had to refuse the writer's post five times, each time sending it on a new
  chain, and then replay the first post with the key that comes with it. The app now remembers what it read, by the
  key each writer's chain is signed with, which no relay can rename, and refuses a post it already read. This holds on
  both paths, under any id the relay gives the writer, and, for an account, across a reconnect that keeps its
  sessions, on both apps. What it still gives up:
  - Past 100,000 chains read, the one read least lately is forgotten. That takes about 17 MB of memory a connection,
    25 MB at most, and as much again while it is kept for the next connection. A relay can get there on its own: it
    can start new chains with a guest or a seat it makes up, or refuse one writer's post again and again. A review
    did it in about half a minute of the app's time and 40 MB sent to it, and those posts show as one message.
    Closing this needs a limit on what a chain first seen late may bring, which is planned for 1.15.
  - On a chain with more than 8 gaps, a post that arrives late into an old gap is refused. Only a relay delivers out
    of order.
  - A fresh start remembers nothing: a disconnect you chose, a restart, a reload of the browser app, and every
    reconnect of a guest. On the old path no key from before opens there. Under the group key a relay can show such
    a connection a post of an epoch it has the key for once more, as it can show one to a new device.
  - On the old path, suppose a member hands you another writer's key as their own, then sends you that writer's post
    before the writer's key reaches you. You see the post under the member's name, and the writer's own copy is
    refused. Under the group key both show, as before 1.14.

  Nothing becomes readable that was not readable already. A writer also hands one reader at most 5 keys at a time,
  which bounds what a made-up request costs, and keeps every key message under the size limit.
- **Two advisories fixed in the lockfile:** `url` 2.5.9 (RUSTSEC-2026-0592, a stack overflow in `Url::origin()` on
  nested `blob:` URLs; the relay has it through l4f-accounts' HTTP client, the desktop app through Tauri) and `cookie`
  0.18.3 (RUSTSEC-2026-0594, private cookie nonces that can repeat after a fork; through Tauri). `async-executor`
  1.14.0, which was yanked, is 1.14.1.

### Added
- **The group epoch key in every text channel and voice room** (`group_key = true`, [GROUP-KEY.md](docs/GROUP-KEY.md)).
  A channel's messages, and a room's voice, video and chat, are under one epoch key, which reaches each member in a
  hybrid welcome (Kyber1024 and X25519) from the channel's keyholders. A post costs its writer the same however many
  read it, where by our sums a first post to 100,000 followers cost the writer about 180 MB down and 17.6 MB up on the live path. A
  newcomer costs the channel one welcome, a leaver a new epoch soon after (writers hold their posts if none comes within
  46 s), and joining a voice room is one welcome, where it was 3 messages to each member. On this machine 100,000
  accounts that keep a channel's history were seated in two minutes, and 50,000 guests connecting 1,000 a second, 95% of
  them seated within 0.3 s (OPERATING §10a).
  - **Keyholders.** Desktop apps help hold the keys of the text channels they are in (*Settings → Help hold keys for text
    channels*, on by default), browsers and guests only as a last resort, and in a voice room the two members with the
    lowest user ids. The member list says "Keys held by …". A browser builds in short steps, 2 ms at a time in a call or
    while hidden, so the call goes on while it holds keys. Switching *Help hold keys* off while the app holds a
    channel's keys hands them over first: the app keeps them until another volunteer, a browser as the last resort,
    has taken them.
  - **What the app says** in the channel: its keys are late; nobody who holds them is online, and a message was not sent;
    keys were made anew, and by whom; new readers of a gated channel, by name. And it warns when this device gave the
    channel's keys to people the server then did not list (also for a channel you no longer have), when an old key of
    your account was listed, when another device published channel keys for your account that your vault does not hold
    (change your password), when the server's keys are older than what this device saw, and when someone who left may
    still hear a room.
  - **Fast new start** (owner, 2026-11-19; at once since 2026-11-22). When every keyholder of a channel is a browser or
    a guest and none is online, as after the only browser holding its keys reloads or the relay restarts, a volunteer
    starts its keys anew at once, where it waited an hour, so someone who joins meanwhile reads what is written then.
    Members check that from the signed headers. A set of keyholders a new start began keeps the hour for an hour, and
    one with a desktop always does. A volunteer that was never seated is first sent the channel's head, so it can make
    the new start.
  - **Kept history under the group key.** A writer's chain lives inside one epoch and is sealed once to the epoch key,
    for every reader at once. Its start is kept for the writer's other devices under the account's kept keys
    (`item.kept`, made at the first sign-in with 1.14), and a writer who shares history gives each newcomer a row of
    1,629 B at each of its chains no link reaches, sealed to the newcomer's kept Kyber1024 key as well as X25519. Those
    rows are not charged to the sharer's quota. The relay keeps them only for newcomers the sharer owes an answer, at
    most its chains no link reaches plus 4 for each (GROUP-KEY.md §8 bounds those), and files a chain's link only to
    the writer's highest chain. A post's kept copy is filed the moment the relay answers that it took the post
    (`EpochPostTaken`), under the epoch the post went under, and a post the relay refused is never kept. A page closed
    within about one round trip of posting can still lose the kept copy; its live readers got the post. `kept_seats`
    (5000) is now cheap to raise, and `kept_window` bounds the key material as well as the messages.
  - **The Load tab lists the groups** of 1,000 seats and more, and any with something amiss: keyholders online, the last
    commit's age, joins and exits waiting, missed deadlines and memory, with warnings that name the channel.
  - **`voipc-server db new-incarnation`**, the last step of every restore of the database (OPERATING §7): every
    channel's keys start anew at the next start, since whoever left after the backup was taken out only in keys the
    backup does not hold. Forgotten, an app whose keys are ahead of the database proves it, and the relay starts that
    channel anew itself, at most once an hour.
  - **`group_key = false`** keeps 1.12's paths, and still serves, read-only, what was kept under the group key. Turned
    on again later, it starts every channel's keys anew. **The switch gap:** an account is seated for a channel's kept
    history from the first time one of its devices signs in with a 1.14 app; kept posts written under the group key
    before then are not readable to it. What was kept before the update stays readable as before.
- **Media edges for big screen shares** (`[pool]`, `voipc-server -c edge.toml edge`): a relay can hand the viewers of
  a share past its first `local_first` (8) to edges, processes of the same binary on machines of their own, so a share
  with thousands of viewers costs it one copy per edge instead of one per viewer. An edge links to the relay and
  proves itself with a secret both hold. It has no page, accounts, files or channels, and sees which addresses watch
  and how big the frames are, never a name, a channel or a key: the sharer's app seals every frame
  (docs/THREAT-MODEL.md). Each viewer the relay places there gets the edge's address, the hash of its certificate and
  a ticket good once, for that edge, for 30 s. A viewer whose edge sends no whole frame for 10 s is moved to another
  edge or back to the relay, and so are the viewers of an edge that goes away, within its 6 s timeout. Viewers over
  the TCP fallback stay on the relay. On this machine, all on loopback: 2000 HD viewers through two edges cost the
  relay 0.04 of a core, where 1000 on the relay alone took 2.2 (both held to 4 CPUs); every frame came, the edge added
  no latency measurable at 1000, and a killed edge's viewers had frames again 6.1 s later on the relay, 7.2 s on the
  other edge. Three edges of 1000 on that one machine got only 73% of frames through: the machine's limit, and no measure
  of edges on machines of their own. The
  Load tab lists the edges, what each carries against its limits, and its last report. Setup and numbers in
  OPERATING.md §10a and §10b.
- **A setup page for the relay** ([voipc.l4f.cc/config.html](https://voipc.l4f.cc/config.html)). Six questions write
  `server.toml`, `server_settings.json` and a `setup.sh` that installs the relay as a systemd service, in Docker or in
  a folder, with its certificate (Let's Encrypt, self-signed or your own), channels from a preset and the firewall;
  Advanced sets every key. No secret is made on the page: each is written as `<generate>`, which the relay refuses,
  and `setup.sh` fills it with `openssl rand -hex 32` on the server. OPERATING.md §13 lists every key, made from the
  same data, and a relay test holds the page's keys, defaults and limits to the code and starts every file it writes.

### Changed
- **Pairing a new device from another of yours needs 1.14 on both and on the server.** The vault key now goes sealed to
  the new device's Kyber1024 key as well as its X25519 key (Security, above). A 1.14 device and an older one cannot pair:
  the older one's key is refused, or the two show different codes, and nothing is handed over. A 1.14 app pairs only
  through a server at 1.14 or later, and says so instead of asking; the recovery key and the password still work
  everywhere.
- **One channel message holds at most 16 KiB, everywhere**: text channels and voice rooms, the group key on or off. The
  composer stops a longer one before it goes and says why, and one refused anyway is marked on its row: "Not sent: one
  message holds at most 16 KiB." A voice room's chat could run to 60 KiB before. Direct messages keep that limit.
- **Opening a quiet channel reads its kept copies again at 3 s and at 10 s**, so a post whose copy was filed a moment
  after the channel opened shows too. The relay learns nothing new from the two extra reads.
- **The browser's module is about 38 KB larger on the wire** (brotli): its Kyber code is built for speed (libcrux at
  opt-level 3), 6 to 11 times faster in Chromium, which a browser holding a channel's keys needs.
- **A big server's lobby is no longer sent whole.** Everyone stands in General, so each app was sent a list of
  everyone online and told of every join there: work that grew with the square of who is online, 197 s of relay
  CPU to let 5000 people in. Now the Online list comes a page at a time as it scrolls, sorted as before
  (sections, then A-Z), with a search box over everyone; how many stand in each channel comes counted. Up to
  `live_lobby` people (2000) an app showing the list still hears each join and leave there, so a small server
  looks as it always did. On this machine 5000 people now connect on 7.9 s of relay CPU at 114 KiB each, and
  25,000 on 2.7 GiB with no packet dropped. Rooms keep their live lists.
- **After a big relay's restart its apps come back spread out**: the first try waits up to a millisecond for each
  person who was online, at most a minute, instead of all of them within the same second.
- **A direct message and a poke name their sender's account**, as a roster row does: blocking by account no longer
  needs the sender to be on a list this app holds.
- **What screen shares and voice rooms may cost is a setting** (`[media]`): viewers of one share (100), the video the
  relay sends in all (1000 Mbit/s, counted at each share's resolution), and people in a voice room that names no limit
  of its own (250; routed rooms keep none). A viewer past a limit is told so, and nothing else changes. **A voice room
  over 250 now refuses the next joiner** until its limit or `voice_room` is raised.
- **A relay with accounts keeps up to 32 connections to its database** (`db_connections`, was 10). A sign-in is a few
  writes, each waiting for the database's disk, and more of them waiting together go in one flush: 50,000 accounts
  coming back after a restart signed in within 51 to 166 s on this machine's disk, and 38 s with Postgres'
  `synchronous_commit` off, where 10 connections got 17,700 in in five minutes. Needs l4f-accounts 0.15.
- **How many password sign-ins a relay takes is a setting** (`[accounts] password_sign_ins_per_15min`, 1000 every
  15 minutes, everyone together). It was fixed at that, about one a second, so a move's first evening kept new devices
  waiting for hours. A remembered device signs in with its key and was never counted.
- **The admin panel has a Load tab**: who is online and where, each share and the video they cost against the budget,
  the relay's memory and processor, datagrams dropped, the last minute's refusals, and warnings where a limit is near,
  asked every two seconds while it is open. A relay with accounts on SQLite and `max_users` above 10,000 says at start
  that Postgres would serve it better.
- **`voice_load` takes `--rooms` and `--speakers`**, and counts what is lost once everyone is in: 20 rooms of 50 with
  three talking in each lost 0.001%, and the numbers are in OPERATING §10a.
- **A sharer is told how many watch at most once a second**, the latest count, where every watch and stop sent one:
  thousands of messages a second for a big share. The first viewer and the last one to go are still told at once:
  the sharer's app starts and stops its capture by them, unless its own preview is open.
- **Above 8 viewers, a sharer gets one loss summary a second** (`VideoLossSummary`): how many of its viewers lost
  frames in the last 2 s, of how many, instead of each viewer's report. The app steps the share down on a majority, as
  before. Up to 8 viewers each report comes as before.
- **A viewer drops a frame it already put together, or an older one**, up to 1000 frames back: a frame that comes
  twice, from the relay and from an edge across a move, or that an edge replays, is not shown again.
- **With edges, `[media] share_viewers` is what the relay serves of a share itself**: its edges carry the rest, each
  up to its own `max_viewers` and `egress_mbit`, and `video_egress_mbit` counts one copy for each edge fed.
- **The relay writes one line a minute about connections, when anything happened**: connects refused and why, setups
  that failed or timed out, how sessions ended (closed by the app, timed out), and UDP datagrams the kernel dropped for
  a full buffer. The line for each connect stays at debug.
- **A screen share starts a little below its quality and climbs once its first frames crossed with no loss for 5 s**,
  in the browser and the desktop apps: at 60 % of its bitrate, full resolution and frame rate. Started at full quality
  on a small uplink, it filled the link for the seconds before the first loss report came back, and voice lost frames
  meanwhile. A climb that meets loss steps back at once instead of after 3 s. On a link with room, a share reaches
  full quality about 5 s after its first frames. Measured on a 6 Mbit/s link with a 720p30 share whose picture does
  not compress: voice lost 1.1-2.3 % over 15 s of talk where it lost 2.3-2.5 %, and 3.6-7.6 % in the first 4 s as the
  share started, where it lost 4.9-7.2 % (this machine, 4 cores, 4 runs against 2). In the browser, a watch on its
  own uplink took the rest (Fixed, below).

### Fixed
- **The sample `server.toml` in OPERATING.md did not start**: its `admin_token = "change-me"` is shorter than the
  16 characters a relay takes. The line is now commented out, with how to make one. ACCOUNTS.md's `[accounts]` block
  lacked `signups_per_hour` and `public_url`.
- **A relay's shutdown or self-update cut off the group key's last writes** (rc.1): it closed the database 500 ms after
  telling the clients, whatever a channel's keys still had queued, so an exit or a keyholder's removal could be lost.
  It now gives them up to 3 s to write it and logs a channel that took longer (OPERATING.md §3).
- **A relay could make a guest's own posts fail without a word for up to an hour** (rc.2; also anyone's in an anonymous
  room). It handed that connection a writer key at the connection's own writing address. The app no longer takes a key
  there.
- **The desktop app reads other members' kept posts in group-key text channels again after a restart, and on a new
  device** (rc.2). Its first read at sign-in named the posts' past epochs before the channel's join was answered, and
  they were given up for the whole connection, so only its own posts came back, under "Some earlier messages here
  can't be opened". A past epoch asked for before its channel is tracked now waits for it. Broken since 1.14.0-rc.1.
- **Turning *Help hold keys* off on a channel's only desktop keyholder stopped its key rounds** (rc.2), so a newcomer's
  message waited ("keys are late") until it was turned on again. The app now hands the keys over first (Added,
  above). Nor does the channel stall for the hour before a new start when the app then reconnects or restarts
  with the switch still off: a desktop that starts with *Help hold keys* off while a text channel's keyholder set still
  names it hands its entry over. It offers the pair the set names, resigns every text channel it holds, and takes the
  offer back at once, at most 3 times in 3 minutes. The relay then keeps it on duty, as no volunteer, until another
  keyholder removes it. A later hand-over, for a set the app meets later, resigns every held entry again.
- **A device switched off from holding keys could still be made a keyholder by a due that was still out** (rc.2). When
  a volunteer takes its offer back, the relay now drops any promotion asked for it, and any Genesis or Regenesis asked
  of it, and tells that due's keyholder or volunteer it is no longer due (`NOT_DUE`).
- **The relay warned "no keyholder online for N min" seconds after a restart** (rc.2), in its log and the Load tab. The
  minutes now count from no earlier than the relay's start, so after a restart it waits for a minute of the new run
  without a keyholder online. A channel whose keys the relay set aside while nobody used them, and took up again
  within the same run, keeps the absence the running relay already saw.
- **A keyholder could decline every due of a channel at each later connection, with "no KRK welcome"** (rc.2): a
  sweep of the relay's key material after a Refresh removed the keyholder's live `KRK` welcome. A `KRK` welcome now
  stays on the relay as long as its keyholder header is the head's: the sweep removes those of the head's generation
  only below the epoch of that generation's last set change, while keyrings still go below the head's epoch.
- **After a relay restart the "Keys held by …" line could stay empty** (rc.2), on the phone while it was in a voice
  room, and in the browser: the set came before any list named its holders, and a set is told once. A list that names
  a holder now tells the line again.
- **In the browser, "Reset all settings" during a call left the microphone sending every frame** while the UI showed
  push-to-talk and "not talking" (from 0.4.0; the desktop has stopped the capture first since 0.10.0). The reset now
  closes the microphone first, and tells every server the mute and deafen it cleared, as the desktop does.
- **After a relay's shutdown notice the capture ran on until the reconnect's first step** (0.5 to 1.5 s), while the UI
  already showed the call gone: a relay that sent the notice and kept the link open went on receiving the microphone.
  Both apps now leave the call locally as the notice comes, as they do for a dead link.
- **After a relay restart, the reconnect walked you into any voice room that now had the old room's name**, with your
  microphone live, even a room with no password in place of one that had one. Rooms that users make do not outlive
  the relay's run, so after a restart a room of that name could be anyone's. The reconnect now puts you back in voice
  by itself only in the same room (the same relay run and room id) or in one of the relay's own rooms, never in a room
  with no password in place of one that had one, and says "Not back in" the room otherwise. Text channels rejoin by
  name, as before.
- **The relay that carries a call could move your open microphone into another of its voice rooms** without an ask, and
  the app showed it as an ordinary room change (0.10.0's "a voice seat needs an ask" covered only a call's start). A
  move the app did not ask for now leaves the call, and the microphone closes at once.
- **"Leave voice" closed the microphone only when the relay answered**: a relay that did not answer kept a
  voice-activated or always-on microphone open. It now closes as you press Leave, and a leave the relay refused is
  sent again.
- **Leave ends the call on screen at once.** The microphone already closed at the tap, but the voice panel ("Voice
  connected Lounge") and the Android call notification stayed until the relay answered the leave, and for good if it
  never did. Both now go at the tap. A leave the relay refuses is still sent again until it is taken.
- **Quitting from the tray, closing the window when there is no tray, and the restart that installs an update now
  sign out of every server**, closing the microphone first and waiting a second at most. Before, the relay kept the
  session for 35 to 40 s: a keyholder that was gone still got its dues, a joiner waited for voice keys, and a quick
  restart's first sign-in was refused ("Answered."). An update that then cannot be installed signs in to them again.
- **When the chosen microphone went away, the capture reopened on the system's default microphone** within about a
  second and said nothing, so pulling a headset's plug went on sending from a laptop's built-in microphone. A capture
  on a chosen microphone now stays off until it is back, and says so. At a call's start a chosen microphone that is
  not there is refused on the desktop; the browser falls back to the default and says so, since its device names
  change with the system default.
- **The audio setup's re-pick and Settings' audio input and output name a saved microphone or speakers that are not
  connected**: the box shows "<name> (not connected)" with a line saying so. Settings is where the "is not connected"
  error sends you. Before, the box was empty and the text did not say why.
- **On the desktop, a push-to-talk key held in the window stayed held for good** when the window lost focus before
  the release, wherever the system-wide key hook is not available (Linux under Wayland without access to the input
  devices): the microphone stayed open. Losing focus now lets go of a push-to-talk hold on every desktop, also one
  the hook saw (a hook does not hear every release: on Windows none reaches it over an elevated window), and a hold
  carried into another window needs a new press there, except under X11 (Known).
- **On the desktop, in voice activation or always on, every release of the push-to-talk key anywhere on the system
  closed the microphone** for the time a capture restart takes (the default key is Space). A release now closes it
  only in push-to-talk mode.
- **In the browser, a push-to-talk release and press while the app reopened a lost microphone left a second capture
  open** that nothing closed (the browser's recording mark stayed on, and both fed the encoder while talking).
- **The mute and deafen marks on your own row in the member list were whatever the relay said**; they now follow your
  own buttons, as the voice bar does.
- **The reconnect's wait on a big relay never applied** (rc.1): the online count it is spread by was cleared one line
  before the reconnect read it, so every app of a relay of 100,000 that went down came back within 0.5 to 1.5 s.
- **Voice lost frames for the first seconds of a screen share from the browser on an uplink too small for it**, and CI's
  capped-link lane was red for it (4.3-8.3 % in the first 4 s, in 6 runs of 6). A browser's video encoder keeps to no
  rate: WebCodecs has no VBV, and Chromium's software H.264 encoder sends what the picture costs whatever bitrate it is
  asked for, in every bitrate mode, "constant" too (on the lane's moving picture 3.2 Mbit/s at 720p30 with 1.8 or 3.0
  asked, 8.4 at 1080p30 with 3 or 5). All of it went to the link at once, and a link smaller than that queued it for the
  3-4 s until a viewer's report stepped the share down: voice came 170-350 ms late where it takes 50, up to 650, and
  much of what the listener counted lost came too late to play. The browser now watches its own uplink, as the desktop
  apps do: over WebTransport by how long the relay takes to ack each frame, how many frames are still out unacked and
  how fast the acks come back (Chromium has no WebTransport `getStats`), over the TCP fallback by a ping through the
  tunnel three times a second while video goes out (the socket's queue shows in nothing a page can read). A queue is
  video backing up while the link delivers at a steady rate, its own: over WebTransport the rate the acks come back at,
  over the TCP fallback the rate between two pongs with video sent between their pings, both of which waited behind a
  queue. Two other things back video up and do not count: a new connection's slow start, whose rate doubles each round
  trip (on a 300 ms round trip a QUIC path's first frames' acks take 0.7-1.3 s, and a TCP connection's window of ten
  segments takes four or five round trips to carry a share's first keyframe), and a path that stalls both ways for a
  moment, as Wi-Fi can, after acks that came on time. Nor does a path that got longer: a queue of ours grows, while a
  longer path is one step up and then flat, flat for its length (a queue of ours that grows slowly is never that flat),
  and becomes the link's new shortest round trip; over the TCP fallback the
  pongs have to keep the link's pace, not the pings'. rc.1 took a round trip that rose once or wandered, on a link with
  room, for a queue, and paced such a share down to 5-7 pictures a second again and again; uneven pongs over the TCP
  fallback did the same there. While there is no queue, the share goes out as before, as fast as
  it comes. Once there is one,
  the share steps down at once instead of after the ladder's 3 s hold, and goes out paced at what the link was seen to
  deliver (half of that for up to a second, to drain what queued), rising slowly while the encoder wants more; the
  browser encodes no new frame while more than 100 ms of video waits, so an encoder over the link sends fewer frames,
  never broken ones. Over the TCP fallback what waits in the socket ahead of the oldest ping still out counts too,
  from the share's start on: voice there waits behind little more than that before any queue is found, and a slow
  start holds the encoder only while it lasts. After 2 s paced with no queue found, the share goes out unpaced again
  to see whether the link still needs pacing; each time that finds the queue again within 3 s, the next try waits
  twice as long, up to 8 s. Voice and control never wait for it. This machine (4 cores), each run followed by one of
  the code before this change on the same lane (measured on the build before the dive-5 changes; those and the rc.2
  fixes were checked in the simulator against these rows and in paired Chromium lanes: capped q6 over WebTransport and
  TCP, and a slow fill):
  - CI's capped lane (6 Mbit/s): voice lost 0-0.53 % in the first 4 s in 3 runs (3.2-6.0 % in the 3 runs before) and
    0-0.13 % over the whole share (0.8-1.5 %), and came 46-47 ms after it was sent, 79 at most. The share stepped down
    0.62-0.67 s after its video started (3.1 s).
  - 4.5 Mbit/s: 0-1.7 % in the first 4 s in 2 runs (7.5-10.0 %), 0-0.4 % over the share (2.0-2.4 %), the step down
    0.64-0.65 s after the video started (4.2-4.3 s).
  - 3 Mbit/s, a link below the start level: 5.7-10.5 % in the first 4 s in 2 runs (13.9-19.3 %), 3.2-3.6 % over the
    share (6.8-9.9 %), the step down 0.67-0.91 s after the video started (4.3-4.8 s), and the viewer drew 9-10 pictures
    a second (6.5-7.5).
  - The TCP fallback under the 6 Mbit/s cap: 0 % in the first 4 s in 2 runs (11.0-13.8 %), 0-0.13 % over the share
    (7.9-10.0 %), the step down 1.3-1.8 s after the video started (24-40 s). With the loopback's MTU at 1500 bytes
    (the lanes' 65536 gives TCP a first window of 640 KB): 0.5 % in the first 4 s (20.1 %), 0.3 % over the share
    (14.2 %), the step down 1.4 s in.
  - Links with room over the TCP fallback, with the loopback's MTU at 1500 bytes, against the run before: a 300 ms round
    trip with the capped lane's picture 0.94-1.00 of its pictures in each 10 s (2 runs), with the 1080p30 one
    0.99-1.16 and voice 0 % in the first 4 s (0.6-1.4 %); a 120 ms round trip with the 1080p30 one 1.00-1.01, with the
    capped lane's picture 0.99-1.03 in 2 runs and 0.88 in a third, in whose 4th second the tunnel stood still for
    1.4 s (voice 6.6 % in the first 4 s there, 0 % before). None found a queue; the hold on what waits in the socket
    skipped 1-39 frames a run. At the loopback's own MTU, where TCP carried much less on a 300 ms round trip (the viewer
    drew 2-8 pictures a second before), the shares that lost 26-35 % of voice over their talk before lost 0.4 % at
    720p30, with no queue found and the viewer drawing 25-30 pictures a second, and 2.9 % at 1080p30, one queue found
    at 2.0 Mbit/s, drawing 9-15.
  - A cap that lifts 15 s into a 1080p30 share of that picture: from the lift on the viewer drew 0.99-1.18 times the
    pictures of the run before in each 10 s, unpaced again 3.5 s after the lift; under the cap voice lost 3.5 % (6.7 %).
  - Links with room, the viewer's pictures in each 10 s against the run before: a 300 ms round trip with the capped
    lane's picture 0.95-1.01 (2 runs), with a 1080p30 one that costs 8.4 Mbit/s 0.94-1.00 in 1 run and 0.83-0.99 in
    another (its first 10 s, in which a new path refuses some 20 of that share's streams before and after this change),
    a 200 ms round trip with that one 0.95-0.99, no delay at 1080p30 1.00 over QUIC and the TCP fallback and at 1080p60
    over the TCP fallback 1.00, with no frame refused. None of these found a queue. A 100 ms round trip with the 1080p30
    picture drew 0.50-2.00 of the run before in 3 runs and found no queue either: the viewer's loss reports at its start
    stepped that share down 3.1 s in, in 2 runs of 3 before this change and 2 of 3 after. With a 200 ms stall every 10 s
    (netem, 0.2 s each) no run found a queue either (6 runs); the viewer's own loss reports step that share down at some
    of the stalls, before and after this change alike, so its 10 s windows came out 0.51-1.97 of the run before. The
    lossy lane found one in 1 run of 3 (Known, below).
- **A browser share over WebTransport whose round trip rose a lot on a link with room was still found queued once eight
  frames or more were out** (rc.2; a 60 fps share from a rise of about 280 ms, a 30 fps share from 400 ms): while the
  step's first acks were on their way, what was out climbed as it does behind a queue, and that climb counted as
  growth (5-12 finds, the ladder down two or three levels, 13-27 pictures a second). Frames out now count their growth
  from when the acks come back after such a gap, and from the ack right after that one if its round trip is 60 ms past
  it. So a rise is no queue either when the frame that left as the path got longer is acked part-way (from 40 to 80 %
  of the step in the simulator), which is how netem and Chromium step a path (rc.2 found such a rise queued up to 12
  times).
- **Over the TCP fallback, a share started again (the last viewer left and another came) found a link at its limit
  about 1.8 s later than the first share did** (rc.2): its first measure reached back to the last share's last frames.
  It now starts from the new share's own video, also when the relay dropped the pongs of the old share's last pings.
- **A browser share over WebTransport a little over its uplink (0.5-4 %) was never found** (rc.2): its queue grows 5-37
  ms a second, under the watch's 20 ms in half a second, so each late spell was learnt as a longer path, the threshold
  doubled each time, and voice waited behind 0.3-0.9 s of video for 30 s and more. A late spell is now learnt as a
  longer path only while its floors stay within 20 ms for each 8 s of it. A real longer path wobbles by a few ms and is
  learnt 2-3 s into its spell.
- **Many people signing in at once stopped the relay signing anyone in.** Past 32 sign-ins at once it told the next
  one it was busy, after its whole handshake, and the app came back with another: 50,000 accounts arriving after a
  restart went from 390 sign-ins a second to 10. A sign-in now waits its turn for up to 10 s.
- **A refused watch stopped your own share**: the relay said it in the words it uses for your own share failing. It now
  says it apart (`WatchRefused`), and your share goes on.
- **A screen share that ends under you says why in words** ("the sharer stopped sharing", "the sharer is no longer in
  the channel"), not the relay's code (`sharer_stopped`, since 0.10.0).
- **About one connect in 2000 hung for 30 s and failed on a busy relay**, with nothing in the relay's log. The QUIC
  library puts only 3 random bytes in a connection id, and the id the relay gave a client in its first answer could be
  one a live connection already held: that client's next packet went to the other connection. The relay now draws 8
  random bytes. At 2000 clients: 16 connects failed in 18 runs before, none in 8 after. It grows with the relay, to one
  connect in 20 at 100,000 online.
- **About two connects in 1000 failed on a busy relay** with "QUIC handshake failed" (H3 frame unexpected or excessive
  load) in its log. The WebTransport library lost the part of a client's settings it had read whenever they arrived in
  two pieces with anything else in between, and read the rest as garbage. Relay and app now build with a fork of it
  carrying the fix (upstream issue #331), until upstream releases one. With the relay held to 2 cores and 1000 clients:
  8 connects failed in 5 runs before, none in 11 after.
- **A request for a channel's history could go unanswered** when it reached an app while its Refresh of that channel's
  member list was under way (one also runs when you join a channel, so two people joining together hit it): the list
  could be from before the asker joined, and the Refresh then counted as the sweep, so no new one came for minutes. The
  app now looks again only at a list asked after the request: a whole sweep follows the Refresh, within the sweep's
  usual budget.
- **On a relay with `group_key = false` (or one from before 1.14), a post could stay locked for someone still in the
  channel** when another person left just as it went out. The relay sends its word that someone left once a second,
  and that word could reach the writer between the post and its key. The writer then refused the key to readers it had
  already named, so they waited for the writer's next post. Now the writer still hands that key, for up to 60 s, to
  whoever it named, and later posts go on a new key. CI hit this in 1 to 5 runs in 100.
- **`npm run build` and `npm run release` work again on a distribution that ships FFmpeg 9.1.** FFmpeg 9.1 added CUDA
  types that `ffmpeg-sys-next` 9.0.1 could not generate bindings for, and enum variants `ffmpeg-next` 9.0.0 did not
  know, so a Linux build stopped in the bindings step. Both crates are updated (9.1.1 and 9.1.0). The released builds
  were not affected: CI builds on Ubuntu's FFmpeg 6.1 and the Windows installer's pinned 8.1.
- **A hidden channel disappeared from its own creator's sidebar** the moment they hid it, unless they stood in it
  (a text channel, or a voice channel they had left), and from whoever had joined a hidden text channel, by an invite
  link say. Only someone holding `voipc:channels` and whoever stood in the voice channel kept it. Now its creator and
  its members keep it too, in the app's sidebar and in the relay's channel layout; everyone else still does not see
  it.

### Known
- **A browser share over WebTransport on a path whose round trip swings by a few times its length** (40 ms, then 140 ms
  for a second, in turn) is still paced down a few times a minute: Chromium's own QUIC queues the share in each long
  spell, and voice waits behind that queue too, so the watch takes it as the queue it is. A single rise, and the
  same swings over the TCP fallback, now keep the share at its full rate.
- **A browser share at 60 fps whose round trip rises over two frame times** (two frames acked part-way) is still found
  queued 2-5 times after the rise, as in rc.2, and so is a rise made of two steps 150 ms apart or a ramp 100-300 ms
  long. The acks' floor takes the second part-way frame for growth.
- **On a far link (150 ms) a browser share 0.5-3 % over its uplink is found 1-6 s later than in rc.1**: its queue has
  to grow 20 ms past the threshold first, so that a step in the round trip is not taken for it, and meanwhile voice
  waits 150-170 ms behind video (3-10 % of voice packets in the simulator, against 0.2-5 % in rc.1; 0 % either way on
  a 40 ms link). A round trip that creeps up on a link with room, such as a queue on the sharer's downlink, gives the
  same acks, so the watch cannot find these sooner without pacing such a share down as rc.1 did.
- **A WebTransport share whose link suddenly drops to one that takes each frame 175 ms longer to carry than the time
  between frames** (13 KB at 30 fps onto 0.5 Mbit/s) is found one frame later than in rc.2 (simulator: 593
  against 560 ms after the drop, 3.6 against 3.4 s of video queued).
- **A relay that withholds an account's group-key vault pages takes with them the seat-key counters only another device
  of the account met**, and every counter on a device that kept none (a new install or browser profile, cleared site
  data, storage off). There, an account's older seat keys are not refused at the fold until the pages come back. A
  device that saw the pages says the account settings are missing, as for the pins (THREAT-MODEL). Pins it holds are
  still checked against every header.
- Watching through an edge was tested in Chromium (the `EDGE=1` lane of test-web.sh, in CI). Firefox, the desktop
  apps and Android were not tried yet, nor an edge or a viewer on another machine.
- **The browser share's uplink watch was measured in Chromium**, a Firefox sharer only under the 6 Mbit/s cap and in
  the Firefox lanes (H.264, on this machine: the capped-link lane at 6, 4.5 and 3 Mbit/s over QUIC and the TCP
  fallback, a cap that lifts, far links with room, delay spikes, and the lossy, TCP, edge and Firefox lanes). **Over
  WebTransport a Firefox sharer keeps the share's behaviour from before this change**: Firefox resolves a WebTransport
  stream's close at once (0-4 ms on a 40 ms round trip), not when the relay acked it, so the watch never sees a queue
  there. Under the 6 Mbit/s cap a Firefox sharer (VP9) lost 3.6 % of voice over its talk with no queue found (3.8 %
  before). **Over the TCP fallback a Firefox sharer runs the ping watch, its pacing and the hold on what waits in the
  socket as Chromium does**: under the 6 Mbit/s cap, with a Chromium viewer on QUIC, it lost 0.8 % of voice over its
  talk with one queue found 3.0 s after its video started (2.9 % before, in one run each), and the uncapped
  Firefox-over-TCP lane passes; no other link was tried with it. A real screen's picture and a real Wi-Fi link were
  not tried; the stalls measured are netem's, 200 ms for 0.2 s every 10 s. A sharer's tab hidden for 6.5 minutes under
  the cap from the share's start lost 0.05 % of voice (0.25 %).
- **What queues before the watch finds it still costs voice.** Over WebTransport it waits for three windows of the
  link's own steady delivery, each 200 ms, three of the shortest round trips the link has shown or two of its own gaps
  between acks, whichever is longest: three, so that a slow start's acks, which come in bursts a round trip apart,
  cannot pass for a link's own rate, and two gaps, so that a link one frame takes 300 ms or more to cross (720p30 at
  about 350 kbit/s, 1080p30 at 930) fills each window; such a link is found 1.8-3.4 s into the share (unit-modelled,
  never found before). On a small link the frames handed meanwhile take a second or more to cross, and voice waits
  behind them: at 3 Mbit/s 5.7-10.5 % (13.9-19.3 % before) in the first 4 s of talk, and a 1080p30 share of that
  picture under the 6 Mbit/s cap 8.1 % (11.2 % before), 3.5 % over its 15 s of talk (6.7 %). Each find counts as loss
  for the ladder, so a link too small for the bottom level is found again every few seconds as the pacing rises or a
  try unpaced meets the queue. The climb, 30 s into a share, still finds the link too small and steps back: in the 4 s
  after it voice lost 3.1 % over WebTransport and 6.6 % over the TCP fallback, one run each. The lossy lane (5 % loss,
  40 ms either way) found a queue that was not one in 1 run of 3: its acks come 40-120 ms late at random and the least
  is the luckiest of them; the share was already at its lowest level there. On a far link with room the share's start
  itself still costs some voice, as before this change, since the watch finds no queue there: on a 300 ms round trip
  with the 1080p30 picture 0-1.7 % in the first 4 s of talk over WebTransport in 3 runs (0-1.6 % before; one earlier
  run lost 2.2 %).
- **Over the TCP fallback the watch needs the pongs of three pings**, the last two of which waited behind a queue with
  video sent between them, so it finds a queue 1.3-1.8 s after the video starts in the capped lane, and its pings take
  3 of the 55 voice packets a second the relay lets each sender send. Until then only the encoder's hold keeps video
  from piling up in the socket, and it sees a queue a round trip late: on a 300 ms round trip with TCP carrying less
  than the share (the loopback's own MTU, Fixed above), a 1080p30 share's voice came up to 2.8 s late in its first 2 s
  and 74 of 200 packets were dropped behind the socket in the next second, 25 % in the first 4 s of talk (35 %
  before); 720p30 lost 1.9 % there (27 %). A hold on a tunnel that stood still lasts as long as it does (1.4 s in one
  run: no frames sent meanwhile, voice up to 1.1 s late behind what was sent before it). A ping whose pong the relay
  dropped holds the encoder until the next ping's pong and times nothing after 2 s, nor once a new share's video
  starts. The 1500-byte-MTU rows are this machine's loopback with netem, no real long path.
- **The desktop apps' share does not watch its uplink the browser's way.** Their encoders keep to the level's rate
  themselves (VBV, up to half a second of it in one frame), QUIC paces what they send, and their uplink watch reads
  QUIC's round trip. The lower start is unit-tested there and builds for Linux and Windows, but no real capture ran it
  yet, and on encoders that cannot change their rate in place (the hardware ones) each level change rebuilds the
  encoder and sends a keyframe, the climb too.
- **Under X11, a push-to-talk hold carried into another X window comes straight back on**: Xwayland lets go of held
  keys and presses them again as the keyboard moves between windows, and the key hook hears that release and press
  (0.5 ms apart) before the app's window hears its focus go, so the microphone stays open until the key is let go in
  the other window. The key is the user's own, held down the whole time. Elsewhere a carried hold needs a new press.
  Also under X11, after a focus change with push-to-talk held, the first press can be refused, and the next one works:
  when the key was let go in a window the key hook does not hear (a Wayland window, without access to the input
  devices), or within 50 ms of the focus change.
- **The group key ran in end-to-end tests** of the relay with the apps' own key code, on SQLite and Postgres, and in the
  browser lanes of test-web.sh (Chromium, and a Chromium and Firefox pair). The desktop apps and Android were not tried
  against it by hand yet, nor keyholders on machines of their own, nor how long a browser's stepped builds take on a busy
  page against the 4 s a keyholder has for an exit's commit.
- **Planned after 1.14**, from the final review and the owner's decisions of 2026-11-22: a key per join, which ends the
  unnamed accounts a relay can seat for up to about 80 minutes per keyholder ask; and an asymmetric hybrid recovery
  slot, so that a password change can give the vault a new key. Neither is an outside cryptographer's review, and
  nor were the deep dives (Security, above).
- **Left open by the final review** (GROUP-KEY.md §7): an exit batch that rides a keyholder change waits for its 60 s
  deadline, so a leaver may read up to 46 s then; a hostile keyholder with the relay can list an account at a counter of
  its choosing, so writers in gated channels where that account sits hold their posts, and its devices warn falsely; a
  keyholder's refusal of a header with a seat that fails its checks does not stick across a walk; for an account a
  keyholder never pinned,
  the relay can still get a seed welcome to a key of its own at about 2^64 work divided by the seats; after an
  account's identity changes, keyholders with no pin for it decline whole seed pages; the rotation a recovery-key reset
  asks for is held in memory only; a promotion in a gated channel checks the candidate's account is seated, not its
  identity key; an honest relay can promote a desktop's old pair while its new one is on the way, which stalls
  keyholders that know the new one; a quantum attacker that also holds a seat in the epoch can plant keys in a welcome.
  The desktop sender's screen-share nonces rest on its encoder never returning two packets of one kind in one call,
  which was not checked on hardware. There is no end-to-end test of a keyholder's pair swap through the relay, nor of a
  seed roll ended at its 24 h.
- **A database outage of more than about 2 s that also loses a commit's answer** leaves the relay one head behind in
  that channel until the relay restarts: it reads the head again for about 2 s to tell whether the commit landed, and
  after that takes it as failed, so every later commit there is refused as built on another and the channel's keys
  stall. Restarting the relay clears it.
- **Kept keys** (`item.kept`): if an account first signs in with 1.14 and joins a channel's history within one vault
  round trip, a sharer that answers twice before the relay has its kept key gives it nothing at those chains. A vault
  that loses `item.kept` does not get the rows made to the old one again. A keyholder of an epoch's set can have a member's kept
  read write a self-row with a key of its choosing under an older seed it never held: it reads nothing more by it, but
  that seed's history row is spoilt for the account. A sharer's rows to newcomers cost the relay
  1,629 B per newcomer at each of its chains no link reaches, and up to 4 more, where a 60 B row once did; a sharer
  that makes such chains on purpose can raise that to about 1.4 GB per newcomer at the default quota (GROUP-KEY.md §8).
  That bound is a little loose in two ways: two sessions answering one newcomer at the same moment can each store
  about one row past it (the per-answer count is read outside the write's transaction), and the quota counts a chain
  start's 60 B self-wrap but not its 60 B group-key seal, so a chain costs its writer about 61 B, not 121 B.

### From 1.13.0, never released on its own

Written for 1.13.0 (protocol 24), which was never released: these changes come with 1.14.0.

#### Changed
- **The Android app draws a watched share at its full frame rate**: it decodes the share in its own WebView with
  WebCodecs, as the browser does, fed the frames over a URI scheme of the app's own (Tauri's IPC carries no bytes on
  Android), instead of decoding with MediaCodec, converting and JPEG-encoding each shown frame and sending it as base64
  text. On the emulator: 1080p30 drawn at 29.7 fps (was 15.5), 720p60 at 57.5 and 1080p60 at 58.7 (were 25 and 15), a
  frame on screen 6-12 ms after it came whole (was 30-40 ms after the JPEG went out). A WebView without a decoder for
  the share's codec, or one that fails on it, hands it back to the native decoder. The desktop apps keep theirs.
- **A Linux sharer with an Intel or AMD GPU encodes on it** (VAAPI), where it used x264 on the processor. Every render
  node is tried, an NVIDIA one never (its VAAPI driver only decodes). On an Intel UHD 770 at 1080p, against x264 as
  shipped: about a fifth of the processor, 2-10 dB sharper text at each rate, and a still screen settles to 20-40 kbit/s
  where x264 kept ~900. NVIDIA keeps NVENC. A machine where VAAPI does not open shares with x264 as before.
  The AppImage carries its own libva 2.20 (from its Ubuntu 24.04 build), which finds drivers only in Ubuntu's path and
  loads none newer than it: on a distribution with a newer libva (Arch, Fedora) or another driver path, the AppImage
  shares with x264. The .deb and builds from source use the system's libva.
  `VOIPC_VIDEO_ENCODER=<FFmpeg encoder>` picks one encoder by name, for testing and support.
- **The Windows share picker shows what each choice would share**: displays and windows are tiles with a picture of
  each (a still drawn by Windows itself, so no capture border flashes and nothing is captured until you start), and a
  window that cannot be pictured (minimised, protected) shows its icon. The names come as fast as before, the
  pictures follow and keep up while the picker is open; arrow keys move between tiles and Enter starts.
- **Sharing on Linux is one step, and "Share again" skips the dialog**: the share picker no longer asks first for a
  screen or a window (the system's dialog offers both, with its own pictures), and a share remembers the portal's
  choice (portals from version 4, as on current KDE and GNOME). The next time, "Share again", with the last picture of
  that share, starts it without the dialog; "Forget it" drops the choice. A remembered choice the portal no longer
  takes is asked for afresh, once. The choice is kept in `settings.json` (0600), see docs/THREAT-MODEL.md. On X11
  the system's dialog now opens over the VoIPC window (on Wayland it still opens on its own).
- **The stream view has its own Share button** (and Stop while sharing) in its header, on the desktop and in a browser:
  in a narrow window (800x600) the stream view covered the voice bar's, so a viewer could not start a share of their
  own without closing the view.
- **Watching a share logs what its frames cost** in the desktop and Android apps: one `share view:` line every 10 s
  while frames come, with frames put together, decoded and shown, the time each step took (p50/p95/max), and how many
  frames the view drew and how long each took from the app to the screen. Nothing is logged while not watching.

#### Fixed
- **A Linux share whose source went away stood frozen and still "live"**: when the shared window closed, or sharing
  was stopped from the desktop, the compositor removed the screen's PipeWire node and the app never noticed, so viewers
  kept a still picture of a share that had ended. The app now sees the node go, ends the share as Stop does (the relay
  and the portal session too) and says why.
- **A share watched on Android could freeze for good**: once the phone's video decoder fell behind and had no input
  buffer free, the app stopped taking its finished pictures out, so the decoder never freed one again and the picture
  stood still until the share changed (seen on the emulator at 1080p30: frozen after 41 s, 8.5 fps drawn until then).
  It now takes them out and tries the frame again: 14.2 fps for the whole minute.
- **A device remembered again left its old key on the relay** (found after 1.12.0): a password or provider sign-in on a
  device that already remembered the account enrolled a new device key, and the relay kept the old one, unused, until
  its 90-day sweep. Once the new key is in, the app now asks the relay to drop the old one (`DeviceForget`, protocol
  24); the relay drops only a key of the signed-in account. On a 1.12 relay the old key stays until the sweep, as before.

### From 1.12.1, never released on its own

A patch to 1.12.0 that was never released: these fixes come with 1.14.0.

#### Fixed
- **On a phone, a toast that stays (a new server's certificate) covered the connect form's first fields** (1.12.0 moved
  the toasts to the top while a dialog is open, off its Connect button): the dialog now moves down under the toasts while
  they are up, and scrolls. The toast also takes the screen's width: centred from half way, a fingerprint stood three
  times as tall.
- **The chat history's lock came before everything**, with no way past it but turning history off or deleting it:
  *Not now* keeps this session's chat in memory, leaves the saved history as it is, and the next start asks again.
- **The account name field let a phone keyboard capitalise and autocorrect the name**, as the guest name field already
  did not.
- **Joining a voice channel with a password from its preview showed #general**, not the room's own chat (without a
  password it already did).
- **A day divider still said "Today" after a phone slept past midnight**: the midnight timer counts only awake time.
  Coming back to the app now catches up.
- **In a narrow chat column (a tablet's, beside both side panels) the message field's hint wrapped**, and the empty
  field stood two lines tall; it is one line, cut short.

## [1.12.0] - 2026-11-15

Protocol 23 (rc.1 was 22: its apps and relays update too). A 1.12 app talks to relays back to 1.0 (protocol 12); update
the apps first, then the relay
([OPERATING.md](docs/OPERATING.md) §8). Two database migrations (`0011_promises.sql`, and `0012_round_c.sql` in rc.2) and
l4f-accounts 0.14.1.

### Security
- **A sign-in is bound to the connection it was made on.** A server you are lured to, which passes your sign-in on to
  the real relay, gets nothing it can use there: a remembered device's answer, a reset, a provider's proof and the
  password's proof each end in the app's own TLS session, and the relay checks them against its end. The provider's code
  is the one your app works out from its own connection, six digits now, and you type it on the relay's page, so through
  a server in between the app and the page hold different codes. A browser cannot read its TLS session; its sign-ins say
  so and an app's never do ([THREAT-MODEL.md](docs/THREAT-MODEL.md)).
- **rc.3: a server in between could make the provider's code match.** rc.2's app worked its code out from any page
  address that began with the provider's own, so a server passing the sign-in on added to the address until the app's code
  was the relay's, in about a second, and a provider sign-up, or the claim of an account nobody had opened yet (such as one
  the move from Discord made), went through it. The app now works the code out only from the address exactly as the
  relay writes it, and refuses any other. An account that already has its keys was never at risk: unlocking it is bound.
- **rc.3: the provider's page asks you to type the code** your app shows, where it offered three to tap: someone who sees
  none of them in their app has nothing to pick, where a tap without looking passed one time in three. A slip can be typed
  again twice; *Cancel* says it was cancelled.
- **rc.3: an account from before 1.12 that signs in through a server in between is told so.** Its password goes the old
  way that once, which such a server can read, and its move to the login key is refused there; the app now says so and
  asks you to change the password from the server's own address, which also signs out every other device and session.
- **The password never leaves the app.** It signs in with a key derived from the password, and the server keeps only the
  key's public half. A new password, deleting the account, a new recovery key and linking a provider prove the password
  the same way. An account from before 1.12 moves the first time it gives its password to a 1.12 app, at a sign-in or
  when a device signed in by its remembered key or a provider confirms it (rc.2: such accounts never moved); from then on
  its old secret opens nothing. That once, the password is confirmed the old way.
- **The relay must end TLS itself**: a proxy that ends it in front of the TCP fallback breaks app sign-ins there (an
  account from before 1.12 still signs in there with its old secret, and cannot move). rc.3: the relay logs a device key,
  login key or provider proof refused as not made on this connection, which is how such a proxy shows; a password there
  reads as wrong, since the relay cannot tell the two apart.

### Changed
- **Your history is your account's.** Signed in, a server shows only what belongs to that account; as a guest, one history
  per server, whatever name you join with. History from before 1.12 goes to the account this device remembers for that
  server, if that is the first to sign in there with 1.12, and stays the guests' otherwise. The history file moves to
  format 8 (`chat_history.bin.v7` keeps the old one for 1.11).
- **Messages read back from the server stand in the order it kept them**, not by each writer's clock: a reply no longer
  sorts above what it answers when two clocks differ.
- **An admin step's refusal ends only that step** (protocol 22): the move's wizard and an undo no longer stop for another
  step's refusal.

### Large servers (rc.2)
Measured on a disk-backed relay before and after; each one has a test.
- **Deleting a channel with a large kept log no longer stops the relay's other writes.** One transaction over a million
  rows held SQLite's only writer for seconds, and sign-ins and posts failed meanwhile. The channel and its readers go at
  once, its rows a few thousand at a time, and a start finishes what a stop left. A second migration,
  `0012_round_c.sql`, keeps that note and adds the indexes below.
- **The archive's tidy pass** went through every row of a channel for each delete wish, every hour (54 s and failed
  writes at 2 million rows); it now reads only the rows a wish names (0.2 s).
- **Reading who keeps a gated channel's log** at start and after group changes asks less per member and decides several at
  once (2.75 s to 0.7 s for 50 full gated channels); the start still waits for it.
- **A group edit** read the list of privilege holders once for every holder online, and every new connection waited for
  each read (2.9 s and 300 ms with 3,000 holders); now once, and nobody waits.
- **Moving many channels or deleting a category** is one database commit instead of one per row.
- **What every connection is told before it joins** (group colours, the server's profile, removal marks) is read once for
  everyone who connects within ten seconds: 500 connections at once waited up to 5.2 s, now 20 ms. A change made in the
  app reaches the next connection at once; one made from the server's shell within ten seconds.
- **Listing an account's direct conversations** at every connect went through every direct message on the server
  (340 ms at a million); now only that account's (5 ms).

### Fixed
- **Android: no notification while the shade was pulled over the app** (rc.3): the page went on saying it was shown and
  focused. The app's window losing focus counts now.
- **A provider sign-in on a device that remembers the account asked to unlock it as a new device** (rc.3). It offers
  *Sign in with this device*, which uses the device's own key.
- **On a phone, a toast that stays (a new server's certificate) covered the connect form's Connect button** (rc.3): with
  a dialog open the toasts go to the top.
- **The relay logs the database migrations it applies** (rc.3); an upgrade's only trace was the migrations table.
- **A voice-only mute during the new-member wait read "Timed out"** until the wait ended (protocol 23): a restriction now
  says what the moderator holds and when the wait ends, each with its own end.
- **A crash right after reading back messages lost them on that device** (desktop): the read position reached the disk
  before the messages did, so they were never read again. It now waits for them.
- **A sign-in through a provider could fail once** when the provider closed a connection as it was reused: l4f-accounts
  0.14.1 opens one per call.
- **Disconnecting and pressing F5 with auto-connect on** took the browser back to the last server as a guest with the
  account's name. Auto-connect opens only what was open.
- **An anonymous room told more than names** (rc.2): a pseudonym's row showed the admin's shield, a moderator's mark,
  the history icon and the maker's crown; everyone heard who made the room and, outside it, who went in; a list with
  their name showed them muted or sharing as they did in the room. None of it goes to anyone but admins now. A modified
  app can still tie a pseudonym to a person by its user id and key ([THREAT-MODEL.md](docs/THREAT-MODEL.md)).
- **Turning history sharing on or off inside an anonymous room** put the history icon back on your pseudonym's row
  for everyone there, undoing the fix above. It stays off that row now.
- **Someone who shares history could show as not sharing** to people outside their voice room, with no Resync button
  and no automatic ask for recent messages, when they turned sharing on within a quarter second of joining the room.
  The switch is no longer lost while their join is still being applied.
- **A text channel you had just made listed nobody, not even you,** for up to ten minutes. Its list is asked as you
  join it now, and a first look that found nothing to ask no longer puts the next one ten minutes away.
- **A new direct-message key put while under a pseudonym** told the other party at that moment; they learn of it at their
  next read now.
- **Lift ban holds for someone who deleted their account themselves**: the next import made their banned row again.
- **Deleting an account takes its imported posts also after it unlinked Discord**: unlinking forgot the Discord id.
- `voipc-import`'s check that it touches no disk failed on the fuzz replay added in 1.11.1.
- The relay logged "session established over the TCP fallback" also for a tunnel the app opened in its QUIC/TCP race
  and closed again unused; on a slow network that failed the browser test's QUIC run. It is logged once the app sends
  on the tunnel now.

## [1.11.1] - release candidate

Protocol 21, as 1.11.0: apps and relays of both versions talk to each other.

### Fixed
- **A new display name or picture reaches everyone connected.** It went only to the people in the person's own channels,
  so someone who saw them from outside, under a public channel's list or in older messages, kept the old one until they
  reconnected. Going to all, it ties nobody to a channel that hides its members or names them by alias.
- **Only an admin or the channel's creator can show a hidden member list again**, as with anonymity. Someone allowed to
  edit channels could switch it off for a moment and read from outside who was in there, with no row in the moderation log.
- **Names like `dc-<number>` are the move's alone.** A guest, a new account and a display name can no longer take one,
  whether or not an account has it, so trying no longer tells anyone which Discord ids were banned on the old server.
  An account that already has such a name keeps it.
- **A message someone deleted from what came from Discord no longer comes back as a thread's title.** When someone else
  opened a thread on it afterwards, the next import filed that thread under its title, which Discord takes from the
  message's words. It is named "Thread" now, as when the thread was there first.
- **`archive_days` no longer cuts a thread off from its newer replies.** A thread whose first message was past the limit
  lost the row that leads into it, while its replies inside the limit stayed out of reach. That row now stays while the
  thread has replies inside the limit, named "Thread" and with none of the old message's words.
- **Undoing an import takes off the threads it opened on an earlier import's messages.** Their names and reply counts
  stayed, and each thread opened empty.
- **Leaving out someone who is banned here by name says why it cannot.** The ban holds their account, so their name and
  Discord id stayed while the dashboard answered done. It asks you to lift that ban under *Bans* first.

- **A sign-in with Facebook opens only Facebook's sign-in dialog.** Any page on www.facebook.com passed the app's check,
  so a hostile relay could open Facebook's link redirector or a page of its own there instead.
- **A Discord name that shows nothing no longer makes a blank row.** A nickname, channel or thread named with only U+2800
  (the usual blank name) or similar characters came over as an empty author, a blank channel row or a blank title. Such
  a name now counts as none: the person's username, `channel-<number>`, or "Thread". A channel made in the app cannot
  have one either.
- **An email-shaped nickname, or an address in a file, sticker or poll name, stays words in what came from Discord.** It
  became a link in someone else's row.
- **The move wizard's lists and notes show Discord's names without what could reorder its own words.** A role named with
  a right-to-left override turned the privileges after it around, under *Power waits for your OK*.
- **A self-signed relay at a link-local IPv6 address with its interface (`fe80::1%eth0`) connects again.** The app had
  refused it since 1.7, before even dialling.

- **An import stopped in the desktop app no longer holds the relay for other admins.** Stop ends only the app's side, so
  while that app stayed connected another admin could neither begin a run nor undo one. A run that sends nothing for 15
  minutes can now be taken over; if its app was only waiting on Discord, it stops at its next step.
- **A sign-in by provider finishes when the browser goes away at the last moment.** Closing the tab, or a phone losing
  its network, while the relay asked the provider left the app waiting until the sign-in expired, up to ten minutes.
- **The provider page says what came of a link or a proof.** It said "Done" when the provider refused, or when the app's
  connection had ended meanwhile, as a phone's app does while the browser is up, and nothing had been linked.
- **A channel delete cut short still finishes.** When the deleting admin's connection ended while members were being put
  out, the channel could stay half deleted, refused as one from channels.json, until the relay restarted. The same held
  for a channel taken by an import's undo.
- **A Discord ban stopped halfway is finished by the next run.** A run stopped between marking an unopened account banned
  and renaming it left the person's real name on it for good.
- **A group a stopped run made is taken up by the next run**, where a second one named `<name>-<number>` came beside it
  and no undo removed the first. One made by hand under that name stays its owner's.
- **A run resumed after its copy of the database was dropped keeps a new one**, `<database>.before-resuming-import-<run>`,
  holding what the run had done before it stopped. The copy it made was named as one from before the run, and deleted at
  once.
- **An emote cut between its upload and the import's record of it is filed under its first name**, also when the server
  was read again before going on. It came a second time as `<name>_2`, and no undo took the first. The desktop app
  remembers this while it stays open.
- **Deleting a category is all or nothing.** A failure halfway could leave its channels moved out with the category still
  there, or the import's record of it naming the next category made by hand, which an undo then took.

- **A channel renamed while you were away keeps what this device holds for it**: its history, its notification level, the
  mark that you left it, and what you deleted there. The app now knows a channel by its stored log as well as its name.
- **A channel renamed onto the name of one deleted earlier no longer wipes that one's history on this device.** The two
  are kept together, as for a channel made again under that name, and nothing deleted in either comes back.
- **An account panel shows its own server's sign-in ways.** With two servers open, one server's answer could land on the
  other's panel, with its linked providers and whether it has a password, and then the panel's steps were refused.
- **A code setup given up by a lost connection no longer comes back later**, unasked, when a provider link finishes on
  that server.
- **A provider list that answers late no longer lands on the server typed since** on the account form.
- **The importer reads the whole left-out list, even while the panel pages through it.** The panel's page answered
  first and passed for the run's, which then stopped reading early and could miss people whose posts were to go.
- **A refused read of the left-out list no longer leaves the next "Leave them out" at Sending…** with Run shut.
- **What came from Discord, after a removal with a search up, shows the removal under the search too**, once you clear
  it.
- **The Users tab keeps its search and its page** when the move dashboard refreshes. It showed the dashboard's first page
  of the same filter.

- **A password on the welcome channel ends it as the welcome**, so new devices no longer land on a channel they cannot
  open. The panel also offers "Not the welcome" on such a channel kept by an older server.
- **A category whose channels are all hidden no longer shows members an empty heading.** It shows for whoever manages
  channels or stands in one of them, as the channels do.
- **A channel made in the app goes below the channels from `channels.json`**, not above every one that had not been
  moved with the arrows yet. Those get their place once, at the next start, in the order they show in.
- **Channel names and descriptions are counted in characters**, as their limits say: 25 Japanese characters were
  refused as over 64. A category's name stays at 64 bytes, since every category goes in one message, and its error now
  says so.
- **A temporary text channel may share the lobby's name**, as a channel made in the panel may.
- **A time-out's line names the moderator's end** while the new-member wait also runs, not the wait's.
- **A group with Manage accounts gets See accounts with it** in the group editor: alone it opened the admin panel on
  the Bans form, with no way to the account list. A panel with no tab for what you hold says so.
- **Your own message forwarded into another channel no longer counts as unread there.**
- **The moderation log no longer calls a deleted channel "a channel you cannot see".**
- **A key in `server_settings.json` that no setting goes by is named in the log** at start: a typo such as
  `new_member_wait_min` turned the raid wait off with nothing to say so. `max_channel_name_len` is documented as what
  it is, the limit for temporary channels.

- **The picture and emote pickers work from the keyboard**: the server icon, your profile picture, and the emote
  manager's files and folder. They could not take focus at all.
- **A mute, time-out or block mark says what it means to a screen reader and on a touch screen.** The words showed only
  on hover; the member menu now shows them too.
- **Unlocking an account on a new device says what is left without a recovery key, another device or a password**:
  nobody can open what it kept, and whoever runs the server can reset it.
- **The admin lists' repeated buttons name their row** to a screen reader ("Delete #news", "Lift the ban on ann").
- **Hide, Delete and Show on what came from Discord, and the group order arrows, are a finger's size** on a touch
  screen.
- **The empty ban list mentions the member list's Actions button**, not right-click alone.
- **A member's group badge stays in sight** when a display name and an @username both show: the name clips instead.
- **A channel's first post rings** for someone who saw the channel while it was still empty.
- **The quiet mode setting has room around its menu** on a phone.
- **The question about keeping copies says what it decides**: whether what you write gets a copy. What others keep
  reaches you either way.
- **In a short window, notifications show at the top**, where they no longer cover a dialog's buttons or its error, such
  as Next on the first-run microphone check at 800x600. A failed connect is also written in the desktop app's log.
- **A newcomer's request for a channel's history is answered when it arrives before the channel is joined** on your
  side, as it can just after you connect. It went unanswered.

- **A relay holds at most 2,000 channels kept here**, from the file, the app and moves together: past some 7,000 the
  list of where each sits no longer fitted one message, and every member's channel list quietly stopped updating. Four
  times Discord's own limit; `channels.json` is counted, never refused.
- **An account's log key can change once a minute, then the wait doubles with each change, up to a day.** Each change
  makes the relay walk every writer and costs every writer in its channels a step at their next post.
- **Saving a group answers at once.** Working out its holders' privileges, which reads every connected account, no
  longer holds the admin's own connection.
- **A server given up on forgets what its sessions kept for a reconnect**, after the reconnect budget runs out or a key
  is refused. It stayed in memory until the app quit.
- **A late yes to "this costs mobile data" goes by what is true then**: someone who left meanwhile is not handed a key,
  and a key that went stale meanwhile is asked for again rather than used.
- **The apps keep only what they asked a relay for, and only so much**: keys nobody asked for, and no end of people
  waiting for an answer, and on a long connection each reconnect another person made.
- **A relay's shutdown no longer logs an error for every connected client.**
- **A relay on SQLite commits without waiting for the disk** (l4f-accounts 0.13.1, `synchronous=NORMAL` beside its
  WAL mode). A move from Discord writes a row at a time, and each commit waited for the disk: the relay's own import
  tests ran in 28 s on an NVMe disk, 47 to 54 s before. A power cut can now lose the last moments of writes; it cannot
  damage the database, and a crash of the relay alone loses nothing.

### Tests
- Rules that held with no test to say so now have one: a gate on a channel's proximity, four admin steps tried by a
  plain member, every `<img>` and picture URL drawing only what a sanitizer wrote, and both commands that open a
  provider's page refusing any other.
- Three new fuzz targets, run each night: an older relay's messages (`compat`), a pairing's frames (`pair`), and
  Discord's JSON and a member's words through the importer (`import`). The relay's provider callback, which no target
  can reach, gets many generated inputs in its tests.

### Documentation
- **Upgrading from 1.6 to 1.11**, the step most relays take, has its own note in [OPERATING.md](docs/OPERATING.md) §8,
  and [COMPATIBILITY.md](docs/COMPATIBILITY.md) lists the keys 1.7 to 1.9 added.
- **Back up `emotes/` with the rest**: after a move from Discord, a database restored without it keeps the move's
  emotes away for good.
- The moderation log's list of rows names the move's; the archive is for accounts, not guests; THREAT-MODEL says 1.11 and
  names the tests that exist.

### Known limits
- **Lift ban** does not hold for someone who deleted their account themselves: the next import bans them again while
  Discord does ([MOVING.md](docs/MOVING.md)).
- Someone who unlinked Discord before deleting their account, and whom the move never knew as a member, keeps the posts
  filed under their Discord id: delete them before unlinking, or an admin removes them by that id
  ([ACCOUNTS.md](docs/ACCOUNTS.md)).

## [1.11.0] - 2026-11-10

Protocol 21 (20 in rc.1, which nothing else speaks: update apps and relay together). This app still talks to relays back to 1.0 (protocol 12), and on an older relay holds back what its
other apps could not read.

### Changed
- **Sharing with newcomers is opt-in now, and on a server with accounts it is a privilege.** *Share recent channel chat with
  newcomers* answers requests with recent chat and gives people who join your older keys to what you kept. It used to start on,
  and ticked in the copies question; it now starts off. **Everyone's saved setting goes off once, with one notice,** because a
  saved "on" could not say whether anyone chose it: turn it back on under Settings → Privacy & data. On a server with accounts it
  also takes a new privilege, *Share history* (`voipc:share_history`), which an admin gives to groups. No group holds it until
  then, the moderator group included; `*` does. It needs no two-factor codes and spares nobody from a kick, and a guest there
  cannot share. Without accounts, or on a relay too old to have it, the switch alone decides. It binds honest apps only: a
  modified app can hand over what it holds, which is still shown as that member's word.
- **Protocol 21.** An app at 21 still talks to relays back to protocol 12; a relay at 21 admits only 21, so 1.11.0-rc.1 apps
  must update.
- **A new way through text channels, in every app.** Protocol 21 adds the live path: following any number of channels is one
  frame and tells nobody, a writer asks who it owes its key just before it posts, readers open the session, a post goes only to
  people its writer has been told of, a quiet member holds a seat and gets a mark each minute, and leaving a gated or hand-joined
  channel, or being put out of one, is pushed to its followers. Being in a text channel no longer shows on the roster, joining or
  leaving one tells nobody else, and a browser writing during a call makes its keys eight at a time.
- **A writer's message no longer waits for its keys.** The post goes first and the key after, so the people reading get it as
  the key reaches them, with the first after about a third of a second. A reader holds a post it has no key for, asks after 10 s,
  and shows a mark at 60 s if it never comes; a post that cannot open no longer shows as a failed line. A chain ends by age as
  well as by someone leaving: at its next post after a minute on a small channel, up to an hour, by how many it named, which
  no relay can stretch.
- **Sessions outlive a reconnect, in memory, for accounts.** An app keeps them for a week at most and 5000 people, by account,
  never on disk, wiped when you disconnect or forget the device; both apps up, a writer's return costs a reader 176 bytes and no
  new session. A guest keeps nothing. Writers replace the keys a session starts from after each round of handing out keys, and
  delete the old ones a minute later, so what is in memory opens no earlier session.
- **Asking a text channel's history for someone is sealed.** The ask and the answer go as direct messages, with the channel inside
  them, so the relay no longer sees which channel. It can no longer check them either: each
  device now does, by one rule, and answers from a budget of its own. Someone under the new-member wait still asks the old way.
  A poke to someone you have no session with waits for one, as a direct message does.
- **An app follows the text channels a server marks, with no announcement.** All of them go in one frame at connect. An
  ordinary post in one lights the row with a dot and no number, a mention a count and a sound; a channel the server asks
  everyone to follow starts at "only what is for you", whatever its size. Text rows no longer show a count. A channel with no
  list of its own (open to everyone on the server, followed by itself) lists who is online, and asking nothing about it means
  opening it tells the relay nothing. Text channels with a gate, and those joined by hand, are listed from a sweep of all
  of them at a moment nobody chose, up to ten minutes old, with Refresh.
- **Chat history is asked for when a channel is first opened, not at a join.** Up to three people who share, one on mobile
  data, and after that only a person's click: *Ask*, *Ask others*, and the button in the header. Nothing retries on a timer.
  An empty channel says what is known: whom it asked, who else shares, and that people wrote there before, never that nobody
  has a copy. Each device decides on an ask alone, and an asker it does not know brings the whole next sweep forward within
  its budget, never that one list.
- **A ring: someone wrote here while you were away.** A row shows it when the relay's last post is past where you read, or a
  post never opened here. It clears when something is read; with nobody left to ask, on opening. Someone new to a channel, and
  a relay that just restarted, show none.
- **New readers are named, where it matters.** In a channel with a gate or joined by hand, a writer's app says "bob can now
  read what you write here" when it first hands bob a key or recent chat, once per name on this device, merged per minute,
  with the whole list a click away past five. An app that saw a gate says so when the gate goes away.
- **Quiet mode.** Off, on mobile data, or always, per device and server, under Settings → Privacy & data: only the channels you
  pick arrive, the others show a ring when someone wrote and ring for no mention until you open them, and direct messages
  still arrive. The server sees which ones you picked and when you open another; opened, a channel goes quiet again ten
  minutes after it leaves the screen, with nobody rotating. It lives on the device, so no server can turn it on.
- **Being kicked from a text channel stays, and losing a gate does not.** A kick leaves the same mark as walking out, by the
  channel's log as well as its name, so a rename while away does not bring you back. Lose a gate and regain it, and your app
  follows the channel again.
- **Kept channel messages move to chains and buckets.** What a writer keeps in a channel on a relay at protocol 21 goes under
  a forward chain, with fresh randomness at each step, sealed once per bucket of about 62 seats, each seat a static wrap, a sealed
  list of who is in it, and links between them, every one bound to its conversation, with known answers worked out apart from
  the code. Someone new costs one row and one step at the writer's next post, however many are seated; someone leaving costs
  about 9 KB rather than a key for everyone, and that writer's next post is under a chain with no path from what they hold. A
  writer's device reads its buckets back from the relay, names anyone on a list it has not named before it seals to them, and a
  list that does not check out is no list: those people go in a new bucket, named. Told someone left a gated channel, it ends its
  chain whatever the relay says next. Who shares gets a link down to older chains, and only who is proven to have held the start
  of a chain, by the writer's own rows, gets index 0 of the one linked to it. A reader is sent only what it can open, opens a row only when
  a message needs it, and is told in one quiet line what it cannot. Following channels takes all their seats in one frame, and a
  silent follow takes a log only up to half of `kept_seats`. Direct conversations, and any relay below 21, stay on epoch keys;
  what a channel kept before goes on opening, and the relay takes no new epoch on a channel. The relay holds each writer to the
  rules (a bucket never grows, a chain is not the newest until its last frame, a seal goes only to a bucket's newest version and
  never to someone gone, at most three new buckets at once) and counts a seat's row at half against the quota. Apps no longer
  take a log key of low order, or one with bytes after it, as endorsed. The desktop history moves to format 7, with a one-time
  copy of the older file.
- **Who you have met no longer has to fit one message.** A person's pins, the identity each other account had when first met,
  go in pages outside the sign-in frame on a relay at protocol 21, up to about 32,000 people where one vault item held about 560.
  Past that a key could be swapped at the next connect with nobody told, so no number of seats could safely go higher. Pages are
  read right after sign-in, an app that stayed up reads only those whose generation moved, and nothing that checks a key, and no
  key job, runs until they are in. A page gone, or older than this device saw or than the index says, is reported as any vault
  item is and never saved over. Nothing is evicted: people met only in open channels stop at half the room, and those from direct
  conversations and gated channels, and whoever you verified, keep the rest. A new pin goes out at most once in five minutes and
  when you sign out, which also ends an upload that grew with the square of the people met; a changed key or a verified person
  goes at once, and a crash costs only that those few are new again. The old item folds in at the first connect. An older build
  leaves the new one alone. A relay at 20 or older keeps the single item and says nothing, unless pins really are in pages it
  cannot hand back.
- **A channel keeps messages for 5000 accounts by default, up from 256.** `kept_seats` still sets it, and silent follows stop at half.
  A writer's first post reaches them all. More joiners than one `LogIndex` carries come after those are answered rather than at the next
  connect, and in the browser who was named as a reader moved from localStorage to IndexedDB, where it cannot crowd out the vault's
  generations. Measured figures are in [docs/OPERATING.md](docs/OPERATING.md).
- **A kept post no longer adds up everything its writer stored.** Far from the quota it goes on the last count for up to an hour; within a
  megabyte of it every post is counted, and a key write always counts again. A writer at the full quota went from about 21 ms a post to 2 ms.
- **A channel keeps its newest messages, and only those.** New `kept_window` in `[accounts]`, 10,000 by default: the hourly
  sweep deletes older messages there for good, once what pushed them out has stood three days and has three more left, so a flood
  that is cleaned up or runs out takes nothing. Direct conversations are exempt.
- **A relay refuses a log key its owner's identity did not endorse, or one of low order.** One member's bad key could stop
  everyone's kept copies in every channel they sat in.
- **Someone who leaves a channel's kept history holding a key there waits to take a seat again:** 10 minutes, doubling each time
  they come back, across channels, up to a day. Each such leave makes every writer there start over at their next post.
- **A person's direct messages come first when the relay lists what is new,** and past 512 conversations the rest come too: a
  person in many channels had direct messages dropped from that list.

### Fixed
- **Someone who joins or comes back just after another person posted reads that person's next post.** A writer skipped
  asking who was new for 2 s after each ask, and the relay sends a post only to the readers its writer was told of, so a
  reader who came in that window missed that writer's posts for good: no later key opens them. A writer asks before every
  post now, and a quick run of posts shares one ask (in rc.2).
- **The relay's log says why a sign-in with Discord failed.** The account system's warnings and errors went to a log target
  the default filter dropped, so a failed provider sign-in or a database error left no line. They are on by default now,
  with hashed addresses and no names ([OPERATING.md](docs/OPERATING.md) §9). A `RUST_LOG` of your own needs `accounts=warn`
  added.
- **A post of yours is no longer lost on your own device by a crash just after it went.** The read cursor passed it and reached
  disk while the post waited up to 2 s for its save: quit in between and it never came back there, though a browser read it from
  the kept copy. A post moves no cursor now, and reads back once at the next read.
- **A sharer with many newcomers no longer loses the connection at every connect.** An answer to about 840 people, or about 595
  for the keys of a version before chains, was one frame past the limit, where the relay ends the connection, voice included. It
  goes in several frames now. And neither app can send a frame the relay would end the connection at: that one message goes,
  with a line in the log.
- **A newcomer's wait on someone who shares ends when the whole answer is in.** The first of its frames ended it: they were told,
  read past chains with no row yet, and were never told again, and an answer cut off was lost for good. Now the last frame ends
  the wait, and an answer cut off goes round again, within seconds or at the next connect. Someone leaving while it goes out
  costs the others nothing.
- **One member with no log key no longer stops everyone's kept posts in a channel.** A member a writer's app cannot reach, with
  no key or none it can trust, gets a row that opens nothing. They are not named, and that writer's posts reach them as messages
  they cannot open, in the quiet line. A first key brings a real row at that writer's next post.
- **A kept post lost because a seat was refused says so.** Written during the wait after leaving, or with a silent follow refused,
  it went with no word. A silent follow stopped at half a log's seats now takes a seat for the post, as asking does.
- **A kept post no longer goes round for ever behind a refusal.** Two out together when a new key was needed each went straight
  out again behind the other, until the relay's budget ran out, and one answer lost on a full queue did the same. They now wait
  for the refusal to settle; what has had no answer for about 30 s is given up on, with a word.
- **Someone who left while a writer was away is named again when they come back.** Only a leave the app was told of at the time
  cleared them from who it had named.
- **A leave ends a writer's chain only if that writer could have reached them.** A guest or anyone else with no seat leaving a
  gated or hand-joined channel spent every writer's budget of 60 new chains an hour, and then their kept posts.
- **Nothing pairwise goes before your pins are read.** While the pages of the pins were out, a hand-off could answer a swapped key with up to 48 KiB of chat, a direct message could open a session on it, and the warning came late or never. Direct messages, pokes, session bundles, room keys and history asks now wait on that device until the pages are in, then each is opened and checked, with any warning first. If the server still has not handed the list over after about 30 seconds, the person is told once.
- **A reconnect goes by the whole channel list.** Past one frame the list arrived as a first part and the rest, and a reconnect chose where to put you back from the first part alone, so a room or hand-joined channel further down was silently not rejoined. Long lists now come as parts told only at their end, on both apps.
- **Opening a channel no longer tells the relay who wrote in it.** A channel holding messages from people not asked yet asked their names as the rows drew, within an eighth of a second. Everyone on the device is now asked at connect, in pages that name no channel, and a kept row's writer as the row comes.
- **Quiet mode cannot put the channel on screen to sleep.** A mode that took effect with it open stopped its posts with nothing to say so, and its read mark then moved past what never came. It now stays whole while on screen and goes quiet ten minutes after it leaves.
- **Nobody asks for chat in an anonymous channel.** Opening one asked up to three people, by name, for a channel whose pseudonym hides who is there, and offered Ask others for answers that could never come.
- **Verify leaves no session behind.** A session it opened could not start a message once the other side's keys were renewed, which they are within the hour, so every direct message from then on arrived as "decryption failed". A bundle with nothing to send over it now opens nothing.
- **A post waiting at a dropped connection says it was not delivered.** It showed as sent whether it waited behind its check, the mobile data question or the pins.
- **A new member's key is not skipped after a lost answer.** The relay counted people as told once it answered, even when the answer came too late, was refused or got a no, and they could not read that writer for up to an hour. The next check now asks for everyone, and only those lacking the key get one. A reader named before the lists of public rooms arrive is picked up the same way, and only a second answer warns about them.
- **A relay can no longer grow what an app holds without end**, through pages of a list or parts of the channel list.
- **A line at the top of a full channel pushes out the oldest message, never the newest.**
- **A ring stays until something is read, across a reconnect and a restart.** Where you read no longer moves to a post that could not open.
- **After a dropped connection you are back on the text channel you had open.** The pane stayed empty after "Reconnected", though the rows were there. It sends nothing new, and asks nobody for chat until you open it yourself, unless the channel is gone or you lost access.
- **Android notifies again.** A direct message, poke or mention never notified, because a WebView behind HOME goes on saying it has focus. It now counts as in view only when the page is also shown.
- **A tap on a toast no longer stops its clock.** Only a mouse over it does, as a touch never says it has left.
- **"On mobile data" works where the network can be read.** The Android app could not see the kind of network, so that mode and the mobile data question never acted; it now asks for the permission to. Where the type cannot be read at all, as on Windows, the mode is not offered.
- **Settings no longer toasts about Discord** for an account with none linked, each time Privacy & data opens.
- **Posts are kept after winning a gate back.** Lost and won back on one connection, the seat in its log stayed gone until the next connect, and every post said "not kept on the server". The relay now puts you out before it sends the new list, which also brings back the one toast that says you lost it.
- **A poke's own row names who it was for**, not "Unknown". "Connection lost" is said once, and goes at the reconnect.
- **A long list of channels no longer holds up voice.** Following or going quiet took the channel map's write lock for every
  id a frame named, and one frame names about 60,000, repeats included. Each id now counts once, and only a text channel there
  is reaches that lock. Asking who is in a channel has a budget of its own.
- **Rows under an old log key do not stay live if the walk that ends them dies.** The relay stored a new key, then walked every
  writer and marked rows under the old one, and a restart or a busy database halfway never walked again, so whoever held the
  old key kept that bucket. A mark now goes in with the key and comes off at the end, and the walk resumes where it stopped, at
  that account's next connect or the next sweep.
- **A copy that needed a new key is no longer lost in slow mode.** A kept post answered with a rekey started the clock though
  nothing was filed, so its retry was refused, and a busy slow channel lost a copy for every arrival or leave. The clock now
  starts with what is filed.
- **Connecting reads no channel's kept rows on SQLite to find direct conversations,** and the read of an account's own key
  wraps at each key frame goes by an index on both databases.
- **Keeping a gated channel to its gate no longer costs a query per seat, or the admin's frame.** A pass reads each account once
  however many logs it sits in, runs hourly and beside whatever asked for it, one at a time, and a group change no longer waits
  for it. Someone away who lost a group from the server's shell is out of that channel's kept messages as they sign in, if the
  hour has not come yet. Winning a gate back no longer makes a seat wait, as if they had walked out, in every channel it gates.
- **A key frame no longer reaches a quiet member.** Sender keys and asks for one now go only to who follows whole.
- **A reader gets down a run of links past a chain never finished.** A chain whose last frame never came dead-ended the way
  down for the hour it lasts, though a later chain linked to the same one.
- **A relay's list of who stands in a channel no longer disappears past some 800 people,** nor its channel list past some 500
  channels: a list too long for one frame now comes in several, and every app reads all of them. The limits that kept a list to
  one frame are gone: a server no longer refuses to start, leaves a channel out or refuses a new one because of its list.
- **A long direct message is no longer sent back to its sender,** who never read the copy.
- **A moderator can clear the profile of someone who has gone,** from the Users tab, and everyone connected sees it at once, not
  at their next connect. Clears now keep to the budget a person's own profile changes have.
- **The Discord move's OK list shows a group's powers whole on a phone,** where the rest was cut off with nowhere to read it.
- **A remembered account comes back on the Account tab,** with its name, not on Guest, where Connect could only say the name
  belongs to an account.
- **In a light theme the first-run device lists and two other lists draw one chevron,** not one repeated across the whole field.
  A device list that names one device twice no longer stops the first-run steps.
- **Only the browser that came back can tap the code on a provider's page.** Whoever started a sign-in held everything the
  tap asked for, so they could send someone their link, wait for that person to approve at the provider, and tap for them:
  claiming that person's waiting account, making an account on their provider id, or linking it to their own. The page now
  carries a key that only the browser the provider sent back receives, for that code. *None of these* ends a sign-in whose
  code is not on the page.
- **One stranger can no longer keep people out of provider sign-in by starting many.** Starts now have a budget per IPv6
  /48 (64 at once, then 6 a minute) and per /32 on top of the one per /64 or IPv4 address, which stays as it was. A full
  table drops the oldest sign-in of whoever holds the most, with one warning a minute in the log, and refuses nobody. A
  limiter no longer stays for good once its budget is whole again.
- **Handing the key to a new device now takes you, on both sides, and the code is typed.** A hostile server could make both
  devices show the same code by answering the new device twice, could try codes unseen because the old device answered before
  anyone was asked, and could hand a new device a vault of its own. Now the old device first asks whether this is you and sends
  nothing before your yes. The new device takes one answer and shows a code, which you type on the old device, which never shows
  it and compares it with the one it worked out. A typo can be typed again three times; then it says no and warns. The new device
  refuses a key from anywhere else, and opens nothing until you say you typed the code. A device that remembers the account
  refuses another key for it, and says so when a server gives the account another name. Your device takes three asks and then one
  per ten minutes, whatever the server does, for as long as the app or page runs. If the old device's field goes away with nothing handed over, it says so. A hostile
  server can still show you a code of its own as text, and only you can catch that: the old device says where the code belongs, a
  code anywhere else is not it, and during a pairing the new device shows no words of the server's. **Update the old device first:
  a device from before this change and one after it cannot pair**, and a device that is not updated stays open to these until it is.
- **A pairing no longer dies ten seconds in on the desktop and Android**, whose read gave up long before a person could reach the
  other device. Over the TCP fallback the same sign-in gave up after 30 seconds of quiet at any step, and the relay after two and a
  half minutes. In the browser it gave up after two and a half minutes in all, and after as much at any prompt, whatever the prompt
  promised. It now waits as long as the server does, on either carrier, and has a Cancel. Asking again after a sign-in died failed
  at once with "Your other device did not answer" or "said no", because the old device still held the last ask, which nothing ended.
  Now the server ends it when the new device goes or asks again, and the old device lets go of an ask nobody ended. An ask
  refused for any reason but the limit of asks no longer counts against what the sign-in may send, so a few refusals can't end a
  sign-in that then gets a yes.
- **A server can no longer take the old device's question off the screen, or raise a provider's dialog by itself.** It could
  replace the field you were typing in with a dialog saying "Your code", close that with a notice saying "confirmed", and so make
  the new device's question read as true with nothing handed over. Nothing replaces that question now but its own pairing's next
  step, and a provider's page and its confirmation count only as the answer to a link or proof you started. In the browser, what
  a server sends before you are signed in reaches the screen only if it belongs to the sign-in. On every client its words stay off
  during a pairing up to your next act after a refusal, the version text of a refusal included.
- **A plain Escape works on the new device's windows.** On *Check your other device* and the question after it Escape did nothing
  until a click, since the focus had gone with the button that led there.
- **A new device's code is not lost behind another server's prompt**, where its window stayed without one when it came up.
- **Your first recovery key shows before the account opens.** If the server then refused the sign-in (a ban, a full server, a lost
  connection) the account was stored, and the only key to it had never been on screen. Going back at the key leaves nothing behind,
  and the next try has a key of its own. A second device racing to open the same account is told its key does not count.
- **A failed sign-in's reason is on screen**, not below the fold of the connect dialog at the window's first size.
- **A dialog with recovery codes comes only after you typed a code to turn them on**, not from whatever a server sends. A yes that
  hands something over goes live a moment after its dialog shows, so a double click on the last dialog cannot land on it.
- **A repeated id from a relay no longer stops the window.** A channel, member, group, invite, ban or sign-in provider listed
  twice threw in the screen that draws the list, in a release build too, and took the whole window with it, other servers
  included, and again at each start with that server on screen. Each of these lists now holds each id once before anything
  draws it.
- **A channel behind a gate now answers like one that is not there.** A kick, a gate change, a kept post and the time a join
  with a password takes all told the two apart. A *Kick* holder outside the gate can put nobody out of the channel any more,
  nor can its creator after losing the group. Refusing to delete a group names a channel only to someone who can see it: a
  *Manage groups* holder outside the gate hears that a channel they cannot see uses the group, not which. Giving or taking a
  group, resetting someone's codes, and saving or deleting a group now ask for the power first, so someone without it can no
  longer test which accounts nobody has opened and which groups exist.
- **A channel closed on Discord after a run and gated here stays narrow.** Nothing marked it private, so someone with
  *Channels* inside the gate could open it again, for everyone. It now counts as private from then on: only an admin opens
  that gate, and while it stands open no run files there. A gate holding `user` counts as open, since every account holds
  that group, and no private rows land behind it.
- **Who was banned on Discord is for admins alone.** Anyone who could read the account list could page through them, named
  `dc-<their Discord id>`: on the *Banned* filter, in a search, among a group's members, or by an id seen earlier. Past `*`
  they are on no list now, the filter is not offered, and such an id answers as one that does not exist.
- **An account nobody has opened no longer hands its privileges to whoever opens it.** A group with privileges given from the
  shell, a plain group that came to hold some while the account stood unopened, and one left on by `admin reclaim` all went to
  whoever next signed in with that Discord login. They now wait for an admin's OK, as a role's power does, and the account's
  history says so. `admin reclaim` refuses the last holder of `*`, and a claim that meets the last `*` on an unopened account is
  refused too, with the log saying what to do: give that group to another account first.
- **Deleting a channel that holds what came from Discord takes an admin.** With *Channels* and a code, someone could delete
  a channel and its whole archive, which no later run brings back. The server says so before asking for a code. A channel that
  holds none can still be deleted as before.
- **A server can no longer tick a private channel's history for you.** On a later run a private channel started ticked if the
  relay said it had read some of it, a channel closed since the dry-run stayed on the same way, and the relay's word set where
  Anonymise started. A private channel now starts off and takes its tick on every run, one closed since the dry-run stays off
  and says so, and Anonymise starts on every time. A private channel you forget to tick falls behind until the next run that
  ticks it.
- **The guides say what a relay's copies of its database do.** A copy a run from Discord makes stays until it is deleted, or
  until a new run pushes it past the last two, and the wizard and *When you are done* now say so. Restoring a copy forgets what
  members deleted since, so the next run files those posts again: use Undo to start over. The sample backup timer now removes
  a relay's copies at 30 days.
- **The promises about readable history name the Discord import,** in the README and on the website: old messages an operator
  moved here are the one thing such a server can read.
- **What a server holds is listed as it is.** The notice for members and the README now name join dates, roles, what each role
  could do and the Discord ids of those banned; the README's short list gains display names, pictures, provider ids and badges;
  neither list calls itself full. `admin reclaim` says that an account's kept messages stay and still count against its quota,
  the threat model says everyone connected sees who may call on everybody, and MOVING and ACCOUNTS say that someone else's post
  naming or forwarding a person stays when that person deletes theirs.

### Fixed
- **A slow or busy device no longer loses the relay's last word.** The relay closed a connection the moment the far end's
  network layer had its last message, which threw it away if the app had not read it yet, and a sign-in answer, a refusal or
  a kick reason became "Connection lost". It now waits for the app to hang up, for up to 5 seconds.
- **A busy relay no longer drops packets for want of room.** Its UDP socket sat at the system's default of 212 KiB, and what
  did not fit was lost without a word: 340,000 packets in one soak at 2000 clients, which slowed every join and could lose
  a connection. It now asks for 8 MiB, and warns at start if the system gives less: see *How big one relay goes* in
  OPERATING.md for the one setting.

### Added
- **What someone deleted, and what closed on Discord, stay that way through a move.** Every run and *Go on* read Discord's
  channels and roles again first, and the relay refuses a channel closed there while its gate here is open. A hide or a
  delete holds through a later run and an undo with a new run, for someone who has left Discord too, and a thread's title
  goes with it.
- **Move a Discord server here**, from *Server admin → Discord move* in the desktop app: channels and categories in
  their order, roles and channel permissions, members, bans, emotes and stickers, and old messages with their threads,
  pins and reactions. A dry-run says what it will do first and writes nothing. A later run takes what is new, Stop
  loses nothing, and Undo takes back what a run made. A network cut keeps the wizard where it stood, with Go on. The
  bot's token stays in memory, goes to discord.com only, and never
  reaches the server. The browser and Android show a card saying why, and everything below it. Read
  [docs/MOVING.md](docs/MOVING.md) first: it has what Discord's rules say and who answers for what.
- **Old messages are not end to end encrypted, and say so.** They were never encrypted, so this server can read them.
  They stay out of the conversation, in a pane labelled "Imported from Discord, unverified. This server can read it.",
  with its own search, threads and pins, for whoever stands in the channel. Nothing of it stays on a device. A private
  channel's history comes only if the owner ticks it, and then only someone with `*` can open its gate. One closed on
  Discord after a run is refused until it has a gate here.
- **People come in with Discord.** The move holds an account for each member. *Continue with Discord* opens it, with the
  name they choose and their badges and gates, on `invite` and `closed` servers too. An account nobody opens goes after
  `unclaimed_days` (`[accounts]`, 90 by default, 0 is never), and frees its name.
- **Power waits for an OK.** Whatever a role could do on Discord goes into a group of its own that nobody holds until the
  owner says OK for that person, with a code. The dashboard counts who has come and lists who waits. A delta never
  widens anything, and an `admin reclaim` of such an account sends it back to waiting. An undo and a new run never link
  Discord back to someone who took it off, nor disable them.
- **Your posts are yours to take back.** Sign in with that Discord and hide or delete your own imported posts, one by
  one or all at once under *Settings → Privacy & data*. What you delete stays gone through a later run, or an undo and a new
  one, also if you have left Discord by then, and a thread you opened then keeps nothing of yours, only a way in to the
  replies. An owner can delete by Discord id on request, or leave someone out before the first run. A ban with removal takes
  imported posts in its span too, by when they were written, and the delete and ban dialogs say so.
- **The Users tab filters** by who signed in, waits or was banned on Discord, with a chip on each row. *Lift ban* on a
  banned row ends that ban here, and no later import brings it back.
- **`archive_days`** in `[accounts]` (0 by default) says how long what came from Discord is kept, by when it was
  written. 0 keeps it until someone removes it.

### Changed
- **Active bans come in pages,** with a search by name and *Show more*. Past some hundreds of rows the list used to be
  too long for one message, and silently never arrived.
- **Password reset** answers the same for an account nobody has opened as for one somebody has.

### Fixed
- A text channel called `general` can be made and edited in the app, as one from `channels.json` always could. A voice
  channel still cannot take the lobby's name.
- Saving a group is refused when the groups' list would no longer fit one message, and says so. It used to succeed,
  and the panel then silently stopped getting the list.
- A group a channel's gate names cannot be deleted by writing its name another way, such as ` CREW `, which only a
  modified app could send.
- Someone with no password, back on a remembered device, can turn two-factor codes on: the question now offers to
  confirm with their provider. It used to tell them to sign in with a password they did not have.

## [1.10.0] - release candidate

Protocol 19. This app still talks to relays back to 1.0 (protocol 12), and on an older relay holds back what its
other apps could not read.

### Added
- **Four new privileges** in the group editor, for the moderation tools: `voipc:restrict`, `voipc:hide`,
  `voipc:reports` and `voipc:modlog`.
- **A moderation log** for holders of `voipc:modlog`, under *Server admin*: who kicked, banned or lifted a ban, in the
  app or from the shell, kicked someone from a channel, cleared a profile, deleted a channel or invited someone to a
  room, when and why. Nobody can
  change or delete a row from the app, and a step whose row cannot be kept does not happen. Rows go after `modlog_days`
  (`[accounts]`, 180 by default), and until then keep the names of accounts since deleted. Someone behind a pseudonym
  stays behind it, whoever acted, and a channel the reader cannot see is not named.
- **Block someone**, from their menu. Their messages fold to one line you can open and light no dot on a stream's chat
  button, their direct messages, pokes, invites and shared history stay quiet, and you do not hear them in a call.
  Nothing is deleted, so unblocking brings it all back. *Settings → Privacy & data* lists who you blocked on that
  server. They are not told, and the server is told nothing: an account keeps the list sealed in its vault, where the server sees only that it changed and about how
  long it is; a guest keeps it on the device. A block does nothing where people go by pseudonyms, and it stops no
  moderator's action.
- **Mute and timeout**, for holders of `voipc:restrict`, from someone's menu, for ten minutes up to until someone lifts
  it. A mute stops their voice and screen share, and a running share stops. A timeout stops those and their posts,
  reactions, pins, edits and deletes included, as well as pokes, invites, new channels, and setting a display name or
  picture. Direct messages stay open, so someone held can still appeal. While you cannot write in a conversation, the
  bin there does not offer to delete what you wrote from the server's copy, and says why: other people's devices could
  not be asked to drop theirs. The server enforces it from the first packet after a reconnect, and it outlasts a
  restart on a relay with accounts. Everyone sees a mark with who and until when; only the person and holders of the
  privilege see why. Setting and lifting one write a row in the moderation log, whose reason shows only to a reader who
  holds that privilege too. You act on anyone holding no more than you do, and never on yourself; a guest goes by
  address, for at most a day, and never binds an account there, nor an admin there by the server's token. A guest off
  posts who connects again goes by `guest` and their tag, since a name is public text.
- **Hide a message**, for holders of `voipc:hide`, from its menu. It collapses to "Removed by" whoever did it with
  *Show anyway* for everyone reading the channel, and *Restore* takes it back. Nothing is deleted: anyone can still open
  it, though it stays out of search, pins and Files, and an honest app hands it to nobody asking for the channel's past.
  It still counts after a reload with the moderator offline, read from the channel's stored log; without a log, or with
  the moderator's copies off, it reaches only those online, and the action says so. Only an admin hides what someone
  holding a privilege wrote. There is no hide in a direct message or an anonymous channel. Slow mode does not hold a
  holder back, since a hide is a post. Each hide and restore writes a row in the moderation log, marked as the
  moderator's own word. For this, the server now tells everyone, guests too, every account holding a privilege, by id
  without names: a server could use that to name a fake moderator, whose worst is a false line and one extra click.
- **Ban and remove their posts**, with *Also remove their posts* in the ban dialog, under *Ban an account*, and as
  *Remove posts* on each row of *Active bans*: the last hour, day or seven days, and for an admin everything kept. It
  takes a fresh code, asked for right there even with the admin panel shut, and only works on someone banned now. What
  the server keeps of their channel messages is deleted for good and stays deleted when the ban ends; their direct
  messages are not touched, being the other party's too. Copies on devices cannot be deleted: everyone is told, also on
  their next connect for as long as the moderation log keeps the row, and those copies collapse to "This server says"
  whoever "removed this with a ban", with *Show anyway*. That line is the server's word, which no moderator signs, so a
  hostile server could use it to hide a message behind one extra click, never to erase one. Only an admin removes the
  posts of someone holding a privilege. Each removal writes a row in the moderation log saying how many went, or
  neither happens. A guest has nothing kept: their removal only hides by name. So does a moderator's removal by a
  pseudonym, where a real name tried against that ban answers as for someone not banned; an admin's deletes by the
  account, and everyone is still told only the pseudonym. A ban's address row reaches the account's posts too when that
  account is banned, and its hint says so. A limited window can bring back an older message they deleted or edited,
  for devices reading the log anew. Files they attached leave the server when they age out.
- **Invite someone to the room you stand in**, for holders of `voipc:channels`, from their menu, in any room, also one
  from `channels.json`, which had no one who could. Accepting passes the room's password, which that privilege could
  change anyway; a gate still holds, and someone outside it is neither asked nor told the room's name. It is an invite,
  so nobody is moved without saying yes, and you hear the answer, not the room's creator. It cannot be sent from behind
  a pseudonym. Each one writes a row in the moderation log.
- **Report a message**, from its menu, to whoever holds `voipc:reports`, a moderator in a hidden channel too. The dialog
  names who would get it and who of them is away, and you can untick anyone and say why. Each gets a direct message with
  the message as you have it, under a line saying who it is from and that the rest is that person's word, and what their
  own copy says: it matches, it says otherwise, it was edited since, or they have none. Someone away gets it when you
  keep it on the server, sealed, until they are back, which you are asked for that one report, also with your copies off.
  There is no queue: a moderator can forward a report into a staff channel, and it stays a report, though a member
  handing over that channel's history passes it on as a plain forward. The dialog closes if you move to another server,
  whose takers are not this report's. The writer is never told, never offered as someone to report to, and someone
  muted, timed out or only reading can still report. The text stays out of system notifications. The server answers who takes reports and passes a direct message like any other: it
  keeps no report, and sees neither the text, your reason, the writer nor the channel. The exception is a message with a
  file: the file goes too by default, and since the server holds that same file in the conversation it came from, it can
  then see which one that was. The dialog says so, and unticking the file sends the words only. Admins take reports, and
  so does the moderator group.
- **A wait for new members**, off by default: `new_member_wait_mins` in `server_settings.json` holds voice, posts and
  direct messages for that long after an account is made or a guest first comes from an address, and a guest counts as
  new again once the wait and one more day have gone by since their last visit. Admins, holders of a privilege and
  anyone in a group other than `user` do not wait, so giving a group ends it at once.

### Changed
- **A pseudonym has eight digits now**, `Guest-48213907`, so that removing someone's posts by theirs does not also hide
  what somebody else wrote under the same name.
- **The moderator group** of a new server hands those four out too. On an existing server it gains them once, on the
  first start of this version, and only if it still holds exactly the old default (`voipc:ban`, `voipc:channels`,
  `voipc:kick`); the server's log says so, and relay self-update can make this happen unattended. A group someone
  has edited is left as it is, and a privilege taken away afterwards is never given back. Giving the group out now
  takes those four as well, as giving any group takes what it hands out.
- **Holding only `voipc:reports` or `voipc:modlog` spares nobody** from a kick or an address ban, as with
  `voipc:mention_all`: they act on nobody.

### Fixed
- **The group editor on an older relay** offers only the privileges that relay has heard of. Ticking `voipc:profiles`
  or `voipc:mention_all` on a relay before 1.9 had the whole group refused.
- **Someone's volume on the desktop** no longer outlasts the call. Leaving voice on a server, or moving it to another
  server, now clears each person's volume and voice effect in the audio engine, as the browser always did. Someone you
  had muted, or unblocked while out of the call, stayed silent when you rejoined while their slider said 100%.
- **A ban from the server's shell** could leave the account in a channel's stored log if it came back before the running
  server had read the ban, so writers went on wrapping new keys to it. It is taken out again when the server reads the
  ban.

## [1.9.0] - release candidate

Protocol 18. A 1.9 app still talks to relays back to 1.0 (protocol 12), and on an older relay holds back what its
other apps could not read. Needs l4f-accounts v0.13.0.

### Added
- **Channels made in the app** that stay until someone deletes them, with **categories** and an order, by anyone
  holding `voipc:channels`, on a relay with accounts. Those from `channels.json` stay the file's, and can be placed
  and ordered too. A **welcome channel** opens the first time someone comes to a server.
- **A group's colour and place**: its badge in that colour, and the member list sections people by their top group.
  Nobody climbs over a group they could not have made. A group's section can be turned off.
- **Display names and profile pictures**, shown beside the `@name` and never instead of it. A name cannot pass for
  another account's. Other people's pictures reach the screen only through the picture sanitizer, like any file.
  `voipc:profiles` clears those of someone holding no more than its holder.
- **What a server calls itself**: a name, description and icon, set by an admin (or `server_name` and
  `server_description` in `server_settings.json`, without accounts). Always shown above the address, and never kept
  in a bookmark.
- **Invite links**: one link for many people, with a limit, an expiry and a starting group, on a relay of any sign-up
  mode but `closed`. Each sign-up still solves the proof of work. It works with a password or through a provider, and
  an admin's invite code now works through a provider too, also on an invite-only relay.
- **`@everyone`, `@here` and `@&badge`**, from members holding `voipc:mention_all`. Every client decides for itself
  and only for a message arriving live: nothing rings later for what happened while away, and a stored copy or
  history handed over never has that power.
- **Channel notifications**: all, mentions or nothing, per channel. Channels over 50 people start on mentions.

### Fixed
- `signups_per_hour` raised one of l4f's two sign-up limits, so a move could still be refused at the lower one.
- A pin from a moderator outside your voice room was dropped: their rights were looked up among the people in that
  room rather than in the channel.
- Someone holding `voipc:channels` but outside a channel's gate could change that channel's password and options by
  its id, though it was hidden from them.
- A privilege given at the moment another check of that account was under way could be undone by the older answer,
  until the next periodic check.
- Two groups with the same badge stopped the member list for everyone showing someone in both.
- A 1.8 app asked a 1.5 or 1.6 relay for a channel's gate, which it could not answer.
- On Postgres, a channel with a very long uid could not have its gate kept.
- In an anonymous channel, a stale roster could tag someone's message with their account, and your own header showed
  your display name beside your pseudonym.
- Whoever held the ban list without being an admin could ban an admin or a moderator by name.
- A moderator's ban kept the real name of someone standing behind a pseudonym, for whoever read the ban list next.
- A banned account stayed in the channels' stored logs, so the writers went on wrapping new keys to it.
- Someone who lost the right to speak while sharing their screen was not told, and their app went on capturing.
- After a relay restart, whoever got the old id of someone allowed to call on everybody could do so until they signed in again.
- The group editor offered Profiles and Call on everybody on relays that refuse a group holding them.
- Forwarding a message into a closed direct conversation marked it unread.
- The nightly check of older relays named releases that do not exist yet.

## [1.8.0] - release candidate

Protocol 17. A 1.8 app still talks to relays back to 1.0 (protocol 12); there it offers no sign-in with a
provider. Needs l4f-accounts v0.12.0.

### Added
- **Sign in with Discord, Google or Facebook**, on a relay with a web address and a public certificate
  (`[accounts] public_url`, each provider's application in the environment). A provider says who you are and
  cannot unlock your messages: a new device also needs the recovery key, another of your devices, or your
  password, and without one of them it gets in nowhere ([docs/ACCOUNTS.md](docs/ACCOUNTS.md)).
- **Accounts without a password**: the first sign-in through a provider opens the account and shows its recovery
  key. `voipc-server admin reclaim <name>` is the way back for someone who lost everything.
- **Linking** a provider to an account, and unlinking it, in the account panel.
- **Approving a new device from another one**, comparing a six-digit code.
- `[accounts] signups_per_hour`.
- `community_load`, which measures how big a relay goes; the results are in docs/OPERATING.md §10a.

### Changed
- An app that pinned a relay's self-signed certificate accepts a new one the public CAs accept, so moving a
  relay to a real certificate does not trip the pin at every renewal.

### Fixed
- **People missing from member lists after many joined at once.** A connection's queue held 256 messages and
  dropped the rest without a word, and every join is told to everyone, so a burst (everybody reconnecting after a
  relay restart) lost members from rosters, or a whole list. Someone missing a member never hands them their keys,
  so that member cannot read them. At 1000 people on two cores, 3858 messages went; none go now. The queue is
  bounded by bytes instead, as much memory as before, and a client that has really stopped reading is disconnected
  rather than left behind.
- An app speaking a newer protocol than a 1.7 relay could not read that relay's member lists. Nothing released
  had hit it yet: it needed this protocol bump.

## [1.7.0] - release candidate

Protocol 16. A 1.7 app still talks to relays back to 1.0 (protocol 12); there the admin
panel shows bans and emotes only, and no badges. Needs l4f-accounts v0.11.0.

### Added
- **Users, groups and privileges in the app** (server menu → *Server admin*), on relays with
  accounts ([docs/ACCOUNTS.md](docs/ACCOUNTS.md)):
  - *Users*: search the accounts, see one's groups and history (what was done to its access,
    by whom, never an address), give and take groups, reset two-factor codes, ban, and make
    or revoke sign-up invites;
  - *Groups*: make, change and delete groups, with a badge and the privileges they hand out,
    and see who is in each.
- **Fine privileges** instead of one moderator role: kick, ban, the ban list, channels, emotes,
  see accounts, manage accounts, manage groups, and everything (admin). The moderator group
  keeps kick, ban and channels; one made before 1.7 is moved over at the first start. Nobody
  hands out more than they hold, and only an admin kicks or bans someone with a privilege.
- **A fresh two-factor code** for steps that hand out power: giving or taking a group with
  privileges, editing or deleting a group, resetting someone's codes. It holds ten minutes.
- **Channel gates**: a channel's settings name the groups that may see and join it, and those
  that may speak there. Outside the first the channel is not there at all; outside the second
  you listen and read, the relay drops what you say, post or share, and the app says
  *Listening only*. Losing the group moves you out, and out of its kept messages. A gate on a
  channel from `channels.json` is kept in the accounts database.
- **Group badges** next to names in the member list, where the account mark shows.

### Changed
- The server menu's shield item reads *Server admin*, and opens the tabs your privileges
  allow.
- Taking away a group without privileges no longer signs the account out (l4f-accounts
  v0.11.0); a group with privileges still does.
- Turning a channel's anonymity off, which shows everyone's real name there, is an admin's or
  the channel creator's: holders of *Channels* (moderators) no longer can.

### Fixed
- **Reloading the browser kept nothing.** With an account and copies on the server, a reload lost
  the conversation: the browser remembered how far it had read but keeps no messages, so it never
  read them back. It reads the newest 500 of each conversation back now, without counting them as
  new, and what you cleared or closed stays that way. A remembered account signs back in by itself
  on a reload (not into voice). Messages with no server copy still go: a guest's, or those of
  somebody with copies off.
- **Direct messages to somebody who had just reconnected went nowhere.** A conversation kept the
  id they had before, so you read "left the server" while they were online, until they wrote first.
  It follows them now. A message kept on the server reaches somebody online at once, instead of at
  their next sign-in, so one that missed them live still arrives.
- **Direct messages that never left.** Writing to somebody in another room with no secure session
  yet queued the message and never asked for one; it waited for good, shown as sent. Now it asks, a
  session they open sends what waited, and the conversation says so when none comes up.
- **Copies silently not kept** for somebody only known from another channel's member list.
- **The same message twice**, its live copy and its stored one, when its writer stood in another room
  or had reconnected. The copy its writer signed wins.
- **Clear and Search were missing** in a direct message opened while in no voice channel.
- **A sign-in with many conversations** could stop reading them for the session, and said "not kept".
  It reads one at a time now and goes on when the relay asks it to wait; reading has its own budget
  on the relay, so it no longer refuses what you write meanwhile.

### Security
- A direct message written from an anonymous channel keeps no server copy: the copy carries your
  account and the live message your pseudonym, so its reader could tie the two.

## [1.6.0] - 2026-11-03

No protocol change: a 1.5 app and relay connect as before. New: this app also talks to relays
back to 1.0 (protocol 12).

### Added
- **Older servers keep working.** The app talks to relays up to three protocols older than its
  own: today every 1.x relay, from 1.0 on. It asks in its own protocol, and when a relay
  answers with an older one, it connects again speaking that one. A banner under the server
  name says which VoIPC the server runs and what is off there until it updates:
  - on 1.4, moving emotes between packs;
  - on 1.3, emotes and stickers;
  - on 1.0, files, emotes, edits, reactions, pins, forwards and a new recovery key.

  What 1.0 apps could not read, the app does not send there. On a 1.4 relay it writes emote
  tokens in the form 1.4 reads ([docs/COMPATIBILITY.md](docs/COMPATIBILITY.md) §1). The
  desktop updater no longer warns about an update that still reaches every server you use.
- **Relays can update themselves** (`[update]`, off by default,
  [docs/OPERATING.md](docs/OPERATING.md) §14):
  - a newer signed release of the same major version is taken `delay_minutes` (default 5)
    after the relay first sees it, and release candidates with `release_candidates = true`;
  - the relay checks the signature against the desktop updater's key, keeps the old binary and
    a copy of a SQLite accounts database, and restarts into the new one;
  - a release that never gets ready is rolled back at the next start and not taken again.

  It needs the binary somewhere the relay's user can write, and is refused in the container.
- `voipc-server --version`, and the version in the start-up line.
- Releases carry `voipc-server-linux-x86_64.sig`, and `latest.json` names the relay build and
  the oldest relay protocol its apps talk to.

### Removed
- **The Classic layout.** Modern and Stage stay. Whoever chose Classic opens in Modern, and
  is not asked to choose again.
- **Chat histories from before 0.12** (file formats 1 to 3) no longer open. The app shows such
  a file as unreadable and leaves it on disk. Every 1.x still opens what 0.12 and later wrote
  ([docs/COMPATIBILITY.md](docs/COMPATIBILITY.md) §4).
- Moving `settings.json` and `chat_history.bin` from next to the program (0.2 and before)
  into the config folder.
- The relay's update notice for clients from before 0.5 (no ALPN): it closes the connection.

### Fixed
- On a phone in Modern, *Mixer* in a member's menu did nothing. It opens the mixer.
- A viewer's keyframe request reaches the sharer's encoder directly, not through the UI, and
  the browser no longer asks its encoder twice.

### Changed
- **Auto-connect no longer needs *Remember connection details*.** On its own it keeps only the
  list of servers you have open. The connect dialog's fields are remembered only with Remember on.
- **Security fixes go to the newest release only** ([SECURITY.md](SECURITY.md)). The promise
  of 90 days of fixes for the previous protocol is gone. Image tags are unchanged.
- **Windows, building on Windows:** the first build downloads the same pinned FFmpeg the
  releases use. `setup.ps1` no longer builds FFmpeg through vcpkg.
- The server configuration reference moved from the README to
  [docs/OPERATING.md](docs/OPERATING.md) §13.
- CI: the browser end-to-end job runs as three parallel parts, and the lossy-link (netem)
  lane now fails the run. Changes to docs only skip the tests. A nightly job builds the
  Windows client on Windows.
- Internal: the relay's control handler is `session.rs` (it was `tcp.rs`, and served every
  transport); its tests live in `session_tests.rs`. The browser build carries one copy of
  sha2, hkdf and hmac instead of two.

## [1.5.0] - 2026-10-31

**Protocol 15: update relays and apps together.** A 1.5 app does not connect to a 1.4
relay, and a 1.4 app does not connect to a 1.5 relay. Relays first: update the server,
then the apps.

### Emotes and stickers

- **One picker for writing and for reactions:** one search finds emoji (by their
  names, as `:joy:`), the server's emotes and its stickers; favourites and the
  recently used come first, then each pack. The arrow keys walk it, Enter in the
  search takes the first match, Escape closes only the picker, Shift+click keeps it
  open, and what is picked goes where the cursor is. Reactions get the same search
  and packs.
- **`:joy:` and its kind:** typing `:` offers emoji by name after the server's emotes,
  and a `:name:` of an emoji turns into it when sent.
- **Favourites:** right-click or hold an emote in the picker, or press one in a
  message, to keep it first. Pressing an emote in a message tells its name and pack
  (a phone has no tooltips).
- **A message of emoji alone is shown big,** as one of emotes already was.
- **Admins:** a chat picture's menu has *Make an emote or sticker…*; the Emotes tab
  copies another connected server's emotes, renames a pack, moves emotes into a
  pack, and exports a pack as a `.zip` that it reads back; a 7TV profile's address
  imports the set it uses; what was just added shows at once, without being
  downloaded again.
- **On mobile data the app asks first,** with the size, before it downloads a
  server's emotes and stickers; otherwise they come on Wi-Fi. *Always download them
  on this server* answers it for good; Settings → Files lists those servers, each
  with *Ask again*, and shows what emotes take on this device, with *Clear*.
- **The Emotes tab shows how much of the server's room they take** (size and count),
  and an import marks what will not fit before it is sent.
- **Removing a pack, or making emotes stickers, is one step** for the server: one
  message, one write, one new list for everyone, not one per emote. Making an emote
  a sticker (or back) no longer downloads it again.
- **Emotes and stickers keep their room while they load,** so the chat does not jump.
- An add whose answer came late can be tried again at once, instead of being "taken"
  for ten minutes.
- **For relays:** a member downloading emotes in a loop is stopped (`429`) before it
  fills the uplink voice needs; `docs/OPERATING.md` §12.
- **An emote or sticker added as its own file goes without its metadata** (EXIF with a
  phone's place, XMP, comments, colour profiles): every member can read the server's
  emotes. Its pictures and frames stay as they were.
- **Pictures are made safe a few at a time, by their size:** two huge photos no
  longer run at once on a phone. A test in CI times the hardest pictures there are.
- Taking a server off the list forgets which of its emotes were used and liked.

### Direct messages

- **Old conversations are listed again.** After a restart or a reconnect, every
  direct conversation this device keeps for the server is back in the sidebar,
  newest first, and opens at once. It no longer waits until the other person writes,
  and a search result in one opens it.
- **Someone who is not here is marked "away".** If you both have accounts and your
  cloud copies are on, you can still write; the server keeps it until they are back.
  A guest who is away can be read but not written to, and the chat says why.
- **Close** (✕ on a row) takes a conversation off the list and keeps its messages. It
  comes back with the next message, or when you open it again.
- **Settings → Appearance** can show the last message and how long ago it was written
  under each conversation. It is off by default, because anyone who sees your screen
  reads it too. A message with a timer is never shown there.
- An open conversation keeps its draft, its reply and its scroll position when its
  person comes back.

### Fixed

- **A crafted GIF could keep every viewer's computer busy** and hold up all
  pictures and emotes for a while. Each frame now counts with its full size,
  before it is read.
- **Emotes in messages bind 128 bits of their picture's hash** (80 in 1.4), so
  nobody can swap the picture under old messages. 1.4's emotes still show.
- **Emotes and stickers take far less memory:** each is made ready on this
  device at connect as before, but only those on screen are loaded. A server
  that is not connected keeps its emotes on this device for 30 days, and the
  browser lets go of them after that too.
- **Downloads of emotes give way to voice** during a call, as file transfers do.
- **Chat pictures open at once when seen again,** without being decrypted and
  made again, and moving ones stand still under reduced motion or "Never move".
- A sticker's code inside text no longer shows the sticker there (the server's
  sticker switch and "Show stickers" hold). A message shows at most 100 emotes.
- An emote that cannot be shown says so (a dotted name with the reason, and a
  "Not shown" mark in the admin list), and is tried once more first.
- A server's list of emotes is checked before use: a bad or repeated name can
  no longer break the pickers.
- The browser app reads emotes and pictures under limits of size and time.
- `:name:` stays as written inside `~~~` code, ``` `` ``` code and addresses.
- Long shared history is never cut inside an emote.
- **Emote import:** closing the panel asks first while an import is open;
  an unreadable or huge file is set aside instead of stopping the import;
  "Add" waits until every file is read, with a summary line; a pack's name
  from a zip or 7TV is cleaned to fit; on Android, no folder button.
- **Stickers:** no sticker while slow mode holds the channel; no Edit on a
  sticker; stickers in threads too; the admin's sticker switch says when it
  could not change.
- **Settings → Files:** an open card stays open when its message gets a
  reaction; removing several copies asks first.
- Settings: the motion choice says when the system asks for less motion, and
  has no "under the pointer" on touch screens. Larger touch targets in the
  emote admin.
- **For relays: an emote added just before the relay stops is kept.** The list
  of emotes is written a moment after a change, and at shutdown too; a restart
  within a second of an upload lost the emote and deleted its file.
- **A turned PNG or WebP no longer goes up sideways** as an emote's original: it
  goes up as the picture made of it, as a turned JPEG already did.
- **An emote's original JPEG ends where its picture ends:** a phone's second
  picture, a motion photo's video and anything else after it are left out with
  the metadata.
- **Rename, Remove pack and Export take the whole pack,** also while the search
  shows only part of it.
- **A link with an emote in its text opens** when the emote is pressed.
- **On mobile data, emotes come only after a yes:** a server with nothing to
  fetch, or a moment back on Wi-Fi, no longer counts as one. The question waits
  while another one you have open is answered.
- An emote whose download failed during a reconnect is fetched again, instead of
  staying empty for the whole connection; so is a first frame that had worked.
- A long message passed on in shared history is no longer cut back to its first
  words by a `<:` written in it.
- The browser app reads an emote of at most 1 MiB, whatever the relay claims, and
  no longer writes every kept emote again at each new list.
- A picture removed from this device in Settings → Files no longer goes on
  showing from memory.
- An emote made a sticker, or back, keeps its proportions.
- *Download* on a picture already shown no longer draws it again.

### Polish from the device run

- **Android: stopping a file while it is still being prepared stops it.** Until
  now × at that moment let a cut-off copy go out anyway.
- **Android with an older system WebView (before Chrome 111):** photos are made
  smaller again instead of asking to send the original every time.
- **Emoji everywhere:** where the system has no picture for one of the app's emoji
  (Windows 10 showed boxes for newer ones), VoIPC draws it with its own copy of
  Noto Color Emoji (150 KB, SIL OFL). Elsewhere emoji keep the system's look, and a
  joined emoji the system would draw as two is left out of the picker.
- **The reactions picker works from the keyboard:** the arrows move one step,
  ArrowUp stays in the search and Tab no longer closes the menu. The picker's
  kinds are one tab stop, walked with the arrow keys.
- **The picker stays on a phone's screen** when it opens while the panes are
  still sliding; on a touch screen its tabs, search and cells are a finger's size,
  a tap does not bring the keyboard up, and the hint says *hold*, not *right-click*.
- **A file's Load and Download can be read on any picture:** solid buttons, and
  the words on the card's own colour. After an error the button says *Try again*.
- **The picture viewer has zoom buttons** (out, back to fit, in) and takes the
  keys as soon as it opens; it covers the chat behind it.
- **Your own pictures show at once** after you send them, and *Show* in
  Settings → Files loads the picture. What others send still waits for *Load*.
- **A moving picture too long or too big to play is shown as its first frame**
  instead of not at all, with a note saying why. It is read no further than
  before, so it costs no more. An emote like that goes up as that frame.
- Pictures that were moving stop when reduced motion or "Never move" is turned on.
- *Original (1:1)* says what it means next to it, and shows when it is on; a
  file over the server's size says so before *Send*; sending shows a percentage.
- Dragging files over the chat shows where they go. The same file is not
  attached twice.
- Your own message is scrolled into view when you send it.
- An emote in a message is a button: Tab reaches it with the message's links,
  and its card opens in the screen. A sticker held by slow mode says so in words.
- On mobile data, the question about downloading emotes waits for the first-run
  questions, and emotes waiting for Wi-Fi show their names.
- `:` offers emoji right after another emoji; a search shows the exact name first.
- **Emote admin on a phone:** the tools wrap, a pack's buttons say which pack,
  rename fields take the cursor, and the size bar follows the palette. One import
  of the same picture twice adds it once; the summary counts what *Add* sends;
  stickers numbered 01, 02… are named after their pack; a copy from another
  server keeps its packs. The tab is called *Emotes and stickers*. On a phone the list
  wraps instead of cutting names, an import says why a row is left out, and
  *Make an emote or sticker…* goes straight to the picture.
- Settings → Files says while it reads and when it cannot, keeps the emote row
  at zero, and *Clear* tells what it freed.
- Placeholders and drop-down menus read clearly in every palette.
- **Joining a voice channel from its preview shows its chat,** not the text
  channel that was open before.
- The *Today* and *Yesterday* dividers move on at midnight.
- A zoomed picture pans as far as its own edges, not into the empty bands beside
  it. Its zoom buttons keep the keyboard: Escape and + − 0 work after *Fit*.
- At a large font size the chat header shortens the channel's name instead of
  pushing its buttons off a phone's screen.
- On a touch screen your own name and status in the drawer can be read: the
  buttons take a row of their own where there is no room.
- Two servers on one address are told apart in the server rail, by their port
  and their colour.
- Closing a conversation with ✕ leaves the keyboard on the next one.
- Dropping files over the chat shows its backdrop on an older Android WebView too.

## [1.4.0] - 2026-10-30

**Protocol 14: update relays and apps together.** A 1.4.0 app does not connect
to a 1.3 relay, and a 1.3 app does not connect to a 1.4.0 relay. Relays first:
update the server, then the apps.

### Emotes and stickers

- **A server's own emotes.** Its admins add them in the admin panel's new
  Emotes tab, and everyone there writes them as `:name:`: a list of matches
  comes up as you type, the emoji picker has a tab for them, and a message of
  emotes alone shows them big. They work as reactions too.
- **Stickers**, off on each server until an admin turns them on: a picture sent
  as a message of its own, from the picker's Stickers tab. Settings →
  Appearance can hide them, and stop moving emotes and stickers moving (always,
  under the pointer, or never; a system that asks for reduced motion gets
  never).
- **Adding them takes one drop.** Pictures, a folder, a `.zip` or a WhatsApp
  `.wastickers`: each is named after its file, made to fit, and shown before it
  goes, with anything that cannot be used set aside and why (a Telegram
  animated sticker, a video, a file that only claims to be a picture, a file of
  a pack that is damaged, encrypted or too big, while the rest of it comes). The
  desktop app also fetches a 7TV emote set, a Twitch channel's BetterTTV emotes,
  or a Discord server's emojis or stickers (with a bot of yours in it; the token
  is used once and kept nowhere).
- **Messages keep the emote they were sent with.** If an admin later puts
  another picture under the name, older messages show the name, not the new
  picture. Renaming keeps them.
- **For relays:** `[emotes]` is a new section, on by default, empty until an
  admin adds some; they are kept in `emotes/` across restarts, readable, and the
  relay never decodes them. An emote or sticker file is at most 1 MiB.
  `docs/OPERATING.md` §12 has every key.

### Pictures are made safe before they are shown

- **No picture somebody else made reaches your app's own image decoder any
  more.** Chat pictures, emotes and stickers are decoded by VoIPC's own
  memory-safe code under fixed limits and shown as a fresh copy it wrote, which
  carries nothing of the file but its pixels. A crafted picture (the kind that
  has broken browsers before) can at worst fail to show. *Download* still saves
  the file exactly as it came. A phone photo is shown the right way up.
- **A moving picture in the chat is drawn at most 1024 pixels a side,** and a
  long one with every other frame (as long, a little choppier): one picture's
  frames take at most 128 MiB of memory. A server may set both, up to 2560
  pixels and 512 MiB: `[files] animation_side` and `animation_mb`
  (`docs/OPERATING.md` §11).
- **AVIF pictures are saved, not shown.**
- **Videos and sounds** still play through your system's decoders, after a
  click. A new switch in Settings → Files turns that off; it starts off in the
  Linux desktop app, whose window runs outside any sandbox.
- **Saving a program asks first** (an `.exe`, a script, an installer, an
  `.apk`…), and on Windows a saved file is marked as downloaded, so Windows warns
  before running it.

### Files

- **Settings → Files** finds files by name, sender, the words with them or
  where they were posted; filters by kind with one click; sorts by recently
  used; shows each file on one line with its preview; saves straight from the
  list; and removes several copies at once.
- **A Files button** in a conversation's header opens that list for just that
  conversation.
- **Files in thread replies.** The composer of a thread takes attachments too.

## [1.3.1] - 2026-10-30

**Protocol 13: update relays and apps together.** A 1.3.1 app does not connect
to a 1.0 relay, and a 1.0 app does not connect to a 1.3.1 relay. 1.3.1 is the
oldest relay and the oldest app that speak protocol 13; every 1.0.x speaks
protocol 12.

**Relays first.** If you run a server, update it before your users update
their apps. If you only use VoIPC, update the app once your server runs 1.3.1,
not before: the 1.0 desktop app offers this update on every server, and once it
is installed it cannot connect to a 1.0 server and does not go back by itself.

- **Desktop (Windows installer, AppImage):** on a server that runs 1.3.1, the
  1.0 app is refused, finds 1.3.1 in its update feed and offers to install it.
- **Android and the `.deb`** have no updater: install the new APK over the old
  one, or the new `.deb`.
- **The browser** needs nothing: it loads the page its server serves.
- **The container image:** a final release moves `:1` and `:latest`, so a relay
  that follows either moves to protocol 13 the day 1.3.1 is published. Pin
  `:1.0` until your users have updated.
- **The way back to 1.0** loses nothing on disk, but it is done by hand on both
  sides: `docs/OPERATING.md` §8 in the repository for the relay,
  `docs/COMPATIBILITY.md` §4 for the app.

1.1.0, 1.2.0 and 1.3.0 were never released on their own. 1.3.1 carries all
three, and their sections below keep the detail.

### What is new since 1.0.0

**1.1: Stage, and VoIPC's own colours**
- **Stage**, a third layout: the call in the middle, a tile for each person
  with a mint ring around whoever talks, and the chat in a drawer.
- **VoIPC night and VoIPC day**, the new default palettes; text on filled
  buttons and badges now reads on every palette.
- **Android:** Back closes what is open, then puts the app in the background
  with the call running; the talk button stays over the stream, room and mixer
  views; every touch target is at least 44 px.
- Keyboard focus is visible everywhere, menus move with the arrow keys, and
  reduced motion is honoured.
- Clearing history, resetting settings, removing someone and trusting a
  changed certificate each ask first.
- **Windows:** the screen-share pop-out no longer freezes VoIPC.

**1.2: chat**
- **Replies**, and **threads** in a side pane, which also gather on their own
  under a busy message (Settings → Appearance turns that off).
- **Markdown**: bold, italic, code, quotes, lists and spoilers, with code
  blocks coloured for 37 languages. HTML shows as text, and an image in
  Markdown is a link that never loads by itself.
- **@mentions**, which mark the message and notify you.
- A **New** line where the unread messages begin.
- **Search** in one conversation or in all of them, on the device: the relay is
  asked nothing.

**1.3: files, and changing what was said**
- **Files and pictures**, sealed on your device under a key of their own. The
  relay keeps the ciphertext so that members can load it later: by default 30
  minutes after anyone last fetched it, a day at most, and nothing past a
  restart.
- Pictures are made smaller by default, which also drops their location and
  camera data; *Original (1:1)* sends one as it is. Nothing downloads until you
  press Load.
- When the relay has let a file go, an app online that still has it sends it
  again, without anything on its screen.
- **Settings → Files** lists the files in your chats, shows which this device
  keeps, and frees the space.
- **Edit** and **delete** your own messages, **react** with an emoji, **pin** a
  message in a channel you manage, and **forward** a message or a file to
  another conversation.

### Upgrade notes

**For relays:**
- **The file cache is on by default** (`[files]`): the relay keeps the
  encrypted blobs in `files/` in its working directory, mode 0700, and wipes
  them at every start. `[files] enabled = false` turns it off. The TLS port now
  offers ALPN `http/1.1` with or without `tcp_fallback`, and the apps fetch
  files from the port they connect to: keep `tcp_port` equal to `udp_port`.
- **No database migration since 1.0.** Back up anyway (`docs/OPERATING.md` §7);
  going back to 1.0 needs no restore. A 1.0 relay refuses a `server.toml` with a
  `[files]` table, so going back means taking it out and deleting `files/`.
- **Image tags:** `:1.3`, `:1` and `:latest` move to 1.3.1; `:1.0` stays on
  1.0 and protocol 12.

**For apps:**
- **The desktop chat history moves to a new format** the first time 1.3.1
  opens it, and the old file stays beside it as `chat_history.bin.v5`. 1.0
  cannot read the new file; it reads the copy once that is renamed to
  `chat_history.bin`. Clearing or deleting the history removes the copy too.
- **Files you send or load are kept on the device** for when you open them
  again, or a member asks for them: on the desktop in `files/` in VoIPC's
  folder (`~/.config/VoIPC` on Linux, `%APPDATA%\VoIPC` on Windows), up to 1 GB
  by default; on Android up to 256 MB; in the browser in memory, for as long as
  the tab is open. Settings → Files changes the limit and removes copies.
- **Accounts made before 1.3** can still have their password reset by any
  device that holds their vault key, as in 1.0, until their owner makes a new
  recovery key (*Your account → Recovery key: New*). From then on only the
  recovery key resets it.
- Everyone is asked once more which layout they want, since there is a new
  one.

### Fixed since 1.0.0

Everything new since 1.0 was reviewed before this release (the relay, the
chat, the files, the release and upgrade path, the new design) and run on Linux,
Windows and Android. The fixes to code that 1.1–1.3 added are not listed
separately, since none of it was released. These change what 1.0.0 did:

- **Game SDK and the FiveM bridge:**
  - a radio press from the FiveM bridge could keep the microphone open after
    the key was let go: its page renewed the 60-second transmit by itself. Now
    only a key still held renews it;
  - your own move to another channel now wins over every game connection, not
    only the one that placed you, and leaving a server counts as a move;
  - the `null` origin is refused, even when it is in the list, so an existing
    setting with it stops working: serve a test page from `localhost` instead
    (`docs/SDK.md`). An origin taken off the list has its open connections
    closed at their next message. Origins must be a plain
    `scheme://host[:port]`, 16 at most, and the confirm dialog lists them one
    per line;
  - each connection may send 200 messages a second, the whole app takes one
    hello a second, and a held transmit is let go when the app falls behind
    with a game's events;
  - the FiveM page connects only to the app on the same machine.
- **Accounts:** a password reset proves the recovery key itself, through a key
  derived from it, which the relay checks. Before, the vault key that every
  remembered device keeps was enough to set a new password without two-factor
  codes and sign every other device out (see the upgrade notes for older
  accounts). A guest whose name looks like an account's, letter for look-alike
  letter, is refused on a relay with accounts. A name the relay gives that no
  account could have (a look-alike letter from another script, an invisible
  character) is warned about like a name taken over. And when someone's key has
  changed, the warning now comes before the first message under the new key,
  not after it.
- **Relay:**
  - a kick that raced its target's own join could leave a member listed in two
    voice rooms;
  - a browser session that never finished setting up held its connection slot
    with no deadline; now it has 10 seconds;
  - a ban landing while someone signed in could miss them;
  - connection limits could be passed by connections racing each other, or
    lose a slot when a connection panicked;
  - a stream of tiny video records took the relay seconds to read, where it
    now takes milliseconds, and a record shorter than a video header ends the
    stream.
- **Apps:**
  - the share decoders on the desktop, Android and in the browser take a
    picture of at most 2048 × 2048 pixels' worth, which every share VoIPC sends
    fits; the browser had no limit, and stops watching a larger one. The
    desktop and Android viewers decode at most 90 frames a second and drop the
    rest;
  - a microphone that Windows blocks says where to allow it, and the app no
    longer shows *Talking* when the microphone did not open;
  - the browser's Opus decoder refuses a packet longer than the limit instead
    of reading part of it as another;
  - Windows: more spellings of a path on another computer are refused;
  - saving the servers you have open, or the last connection, never makes a
    server whose certificate was checked against the public authorities one
    whose self-signed certificate is accepted; only saving that server, through
    its confirm, does;
  - an invite link to a voice channel, opened in the browser, shows the channel
    and asks *Join voice in …?* before it seats you in the call;
  - an invite link to a text channel opens that channel; it used to leave you
    where you were.

## [1.3.0] - not released on its own (in 1.3.1)

Protocol 13. Files in chat, and changing what was said: edit, delete,
reactions, pins and forward. Every app on a relay has to understand these, so
they wait for a protocol bump: a 1.2 app would have shown an edit or a reaction
as a message from a newer VoIPC, and a file as its caption alone.

### Files and pictures

- **Attach a file** with the paperclip, by pasting it, or by dropping it on the
  chat, in a channel or a direct message (whichever room the other person is
  talking in). Your app seals it before it leaves the device, under a key of its own
  that travels only inside the end-to-end encrypted message; the relay holds a
  blob it cannot open. The relay sets the largest file (10 MB by default), and
  the attach button is not there when a relay keeps no files.
- **Pictures are made smaller by default**: a still photo is redrawn at most
  2560 px on its long side, as WebP (JPEG where WebP cannot be written) or PNG
  for a PNG, and keeps none of its location or camera data. *Original (1:1)* on
  its chip sends it as it is. A photo that cannot be redrawn here (HEIC, mostly)
  asks before it goes as it is. Moving pictures, video and sound go as they
  are, and their chip says they may carry location data; any other file is
  compressed before it is sealed, when that makes it smaller.
- **Nothing downloads by itself.** A file shows as a card with its name, size
  and, for a picture or a video, a blurred 16 × 16 preview that came inside the
  message. *Load* fetches and opens it; *Download* saves it (a save dialog on the
  desktop and Android, a download in the browser). Pictures show in the chat
  and open large; video and sound play only when you press play. A file that
  is not a picture, video or sound VoIPC can show (an SVG, a web page, a PDF) is
  never opened, only saved.
- **The relay keeps a file for a while**: by default 30 minutes after anyone
  last fetched it, and a day after it arrived at most. Every restart wipes the
  cache. When it has gone, *Load* asks the members of that conversation who are
  online: an app that still has the file and its message sends it again, with
  nothing on its screen, and the card loads. Otherwise it says that nobody
  online has the file.
- **In a voice call, files take their time**: uploads and downloads go in
  small steps with pauses, so that your voice stays clean on a busy link. A
  transfer takes two to five times as long as outside a call.
- **Settings → Files** lists every file in your chats: sort, filter and group
  them, see which this device keeps, open one, go to its message, or remove the
  copy. On the desktop it also sets how much space the copies may take.
- Search finds files by name, and a reply to a file shows its name.

### Edit, delete, react, pin and forward

- **Edit** your own message in place; it shows *(edited)*. An edit never changes
  the message's destruction timer.
- **Delete** your own message, after a confirm. Every app removes it, but a
  member's device may already have shown or kept it.
- **React** with an emoji from the tools, the menu or the picker. Reactions show
  as chips under the message with a count; press one to add or take back yours,
  and point at it for the names.
- **Pin** a message in a channel you manage (its creator, an admin or a
  moderator). The pin button in the channel header counts the pins and lists
  them, newest first, and a pin leads to its message. A pin counts only from
  someone the member list shows as a manager.
- **Forward** a message, a file included, to another text channel you are in,
  your voice channel or a direct conversation on the same server. It arrives
  marked *Forwarded from* its author, and never outlives the original's
  destruction timer.
- A guest can edit and delete only what they wrote in the same session. In an
  announcement channel or under slow mode, a reaction, an edit or a delete
  counts as a post.

### For relays

- **`[files]`**, a new section that is on by default: the encrypted blobs in
  `files/` in the working directory, wiped at every start, with limits on size,
  age, total space and bytes per hour per connection and per address
  (`docs/OPERATING.md` §11). `enabled = false` turns it off.
- File bytes go over HTTPS on the TLS port (`/f/v1/`), never over the QUIC
  connection that carries voice, so the port now also offers ALPN `http/1.1`.
  The relay warns at start when `tcp_port` differs from `udp_port`.

## [1.2.0] - not released on its own (in 1.3.1)

Chat grows up: answers, threads, formatting, mentions and search. 1.2.0 itself
changed nothing on the wire: what a 1.2 app adds rides inside the end-to-end
encryption, where a 1.0 or 1.1 app would read the plain text and ignore the
rest. The relay sees none of it. It ships in 1.3.1, which speaks protocol 13.

The desktop chat history moves to a new format. When 1.3.1 first opens a 1.0
or 1.1 history, it keeps a copy of the old file beside it
(`chat_history.bin.v5`). 1.0 and 1.1 cannot open the new file; they open the
copy once it is renamed to `chat_history.bin` (`docs/COMPATIBILITY.md` §4).

### Replies and threads

- **Reply to a message**: point at it, or long-press on a phone, and pick
  Reply. Your message shows a line quoting what it answers; press the line and
  the chat goes to that message and marks it for a moment. Only the message's
  id travels, never a copy of its text, so a reply cannot keep a message alive
  past its destruction timer. An answer to something you wrote is marked, and
  tells you when the app is in the background.
- **Threads**: "Reply in thread" opens a side pane (a full-width one on a phone)
  for a conversation under one message, and the main chat shows only how many
  replies it has. When a message draws three replies or more from at least two
  people, the replies gather into a thread on their own. Settings → Appearance
  turns that off.
- Every message has its tools (Reply, Reply in thread, Copy text) on hover and
  in its right-click or long-press menu. The keyboard moves between messages
  with the arrow keys and reaches the same tools.

### Formatting

- Messages understand Markdown: **bold**, *italic*, ~~strikethrough~~, `code`,
  quotes, lists, headings and `||spoilers||`. A fenced code block keeps its
  lines, scrolls instead of wrapping, has a Copy button, and is coloured for
  37 common languages (` ```rust `, ` ```python `, …). Every palette has its own
  code colours, checked for contrast.
- HTML in a message is shown as the text it is, never run, and an image in
  Markdown is a link that never loads by itself. A link with other words on it
  shows its real address before you copy it.
- The message box grows as you type, and Shift+Enter starts a new line.

### Mentions, unread and search

- **@mentions**: type `@` for a list of the people in the channel. A message
  that names you is marked and tells you when the app is in the background.
  Anonymous channels have no mentions, because everyone there sees other names.
- A **New** line marks where the unread messages begin when you open a
  conversation, with a button to jump to it.
- **Search** (the magnifier, or Ctrl+F in the chat) finds messages in the open
  conversation or in every conversation on this device, without asking the
  relay anything.

## [1.1.0] - not released on its own (in 1.3.1)

A design pass over every surface: the app on Linux, Windows, Android and in the
browser, and the website. A new layout, Stage, is the headline, so this is a
minor release. 1.1.0 itself changed nothing on the wire, so it would have
talked to 1.0.0 apps and relays; it ships in 1.3.1, which speaks protocol 13.

### Stage: the call in the middle

- **A third layout.** Modern and Classic put the chat in the centre. Stage puts
  the call there: a tile for each person in your voice channel, a mint ring
  around whoever is talking, the voice controls docked under it. Watching a
  share puts the share on the stage, with the people in a strip under it.
  The chat is a drawer beside it (a sheet from below on a phone), shut until
  you ask for it. Out of a call, the stage lists the voice channels to go into.
- Everyone is asked once more which layout they want, since there is a new one
  to choose. Switch any time in Settings → Appearance.

### VoIPC's own colours

- **VoIPC night and VoIPC day** are the new defaults, taken from the logo:
  charcoal, and one mint that means *live* — somebody talking, the talk button,
  a live share, the connected state, and the action a dialog is for. A palette
  you had already chosen stays as it is. Without a choice, the app follows the
  system's light or dark setting at every start.
- The original navy palette is called **Navy** now; Slate dark and Slate light
  are unchanged.
- Text on filled buttons and badges reads on every palette: the white on blue
  and green fills was under the 4.5:1 contrast minimum. Every palette now has its
  own colour for text on a fill, and the unit tests check it.
- Initials on avatars read on every avatar colour (white on the old yellow was
  1.3:1), and the avatar colours are VoIPC's own.
- Selected tabs and cards, toggles that are on, ticked boxes and slider fills
  are drawn in ink rather than the accent, which in VoIPC night is the mint that
  means live; unread counts are ink badges.

### Android

- **Back closes what is open** — a menu, a dialog, the stream or mixer view, a
  drawer — before it leaves, and leaving puts the app in the background with the
  call still running instead of closing it.
- The push-to-talk button stays on screen over the stream, room and mixer views,
  so you can talk while watching a share.
- The keyboard no longer covers the message box.
- The window starts in the colour of the palette you chose, or of the system's
  light or dark mode, instead of flashing white.
- **Settings → Voice & video says how your microphone opens, and changes it, before you
  join.** On a phone the only switch was in the voice bar, which exists only in a
  call, so a stored "Always on" opened the microphone the moment you joined.
- Changing the system's font or display size no longer reloads the app and takes
  you out of the call view.
- The keyboard no longer capitalises and spaces the server address or the invite
  link, and the port and tag fields fit their digits at any text size.
- On a touch screen the header buttons, row actions, member menus, panel buttons,
  the voice bar's buttons, mode list and sliders, and the share viewer's controls
  are at least 44 px, and channel and member rows grow to match.
- A shared screen can be pinch-zoomed and panned, and fullscreen keeps the bar
  with Stop on it.

### Keyboard and screen readers

- Push to talk in the browser kept stopping after you touched a slider or a
  checkbox, until you clicked somewhere else. Fixed; and Space on a button you
  reached with the keyboard presses that button again.
- Keyboard focus is visible on every control; menus (the member menu, the server
  header, the server rail) move with the arrow keys and give focus back when
  they close; the room's people move with the arrow keys; panel edges resize with
  them; key capture lets Escape cancel and Tab move on.
- Sliders, toggles and the talk buttons say what they are and whether they are
  on; errors in dialogs are read out.
- Reduced motion is honoured everywhere.

### Safer by default

- Clearing all chat history, clearing a conversation, resetting all settings,
  removing someone from a channel and trusting a server certificate that changed
  each ask first, and say exactly what goes. A certificate prompt shows both
  fingerprints, the remembered one and the one offered now.
- Clearing all history says so when the saved copy could not be removed, instead
  of reporting success either way.
- Errors stay on screen until you close them; any toast waits while you point at it.

### Fixed on Windows

- **The screen-share pop-out froze VoIPC** (since 1.0.0): it opened a blank
  window, and every control after it — mute, Stop watching, even Quit — hung
  until the app was ended in Task Manager. The window is now made off the main
  thread, as WebView2 requires.

### Everything else

- Settings is split into Voice & video, Appearance, Sounds & alerts, Privacy &
  data, Games and About, with a list of keyboard shortcuts; the title and tabs
  stay put while a tab scrolls, and the tabs take a second row rather than
  hiding About past the edge of a narrow window.
- Dialogs fit the smallest window (640×480) and scroll instead of hiding their
  buttons.
- A start shows your palette from the first frame, and the connect dialog and
  the chat-history question wait for your settings, instead of flashing the
  defaults, an empty address or "Set up chat history" first.
- Chat shows a divider for each day, the full date on every time, and a "Jump to
  latest" button when you have scrolled back.
- Channel headers keep a channel's name as written and show a speaker for a
  voice channel, not `#`.
- The phone's Classic layout loses its title bar (the gear is in the status bar)
  and its voice bar takes two rows instead of three.
- Copy, paste and spelling suggestions are back in the message box's right-click
  menu.
- Share frames go only to the window that shows them, and the stream statistics
  are polled only while a share is sent or watched.
- The share viewer's header holds still: the statistics changing every second
  no longer move Stop watching around. A share that was running before you
  joined shows its sharer's name instead of "Unknown".
- The website is redesigned around a server browser, with direct downloads for
  each system, self-hosted fonts and current screenshots. `node
  tools/screenshots.mjs` captures every layout and palette against a scratch
  relay; `--website` writes the site's images.
- `DESIGN.md` and `PRODUCT.md` record the design system and the product it
  serves.

## [1.0.0] - 2026-10-25

Protocol version 12: a 0.12 app and a 1.0 relay do not talk to each other, so
update both. A 0.12 app has no updater, so install 1.0 by hand once. From 1.0
on, an app and a relay connect whenever they speak the same protocol version,
whatever their version numbers; `docs/COMPATIBILITY.md` in the repository
lists what every 1.x keeps.

The first stable release: post-quantum end-to-end encryption, changing and
resetting your password, bans that outlast a restart, deleting your account
and its kept copies, echo cancellation on the desktop and on Android, a desktop
app that updates itself, and release files anyone can check against this
repository.

### End-to-end encryption and protocol

- **Post-quantum sessions.** libsignal moves from v0.67.2 to v0.105.4. Every
  direct session now starts with PQXDH (X25519 plus Kyber1024) and runs the
  Double Ratchet together with SPQR, Signal's post-quantum ratchet. Each
  connection publishes a signed Kyber1024 last-resort pre-key, and a session
  start that is replayed against it is refused
- **Pre-keys are refilled.** When the relay has handed out most of a
  member's one-time pre-keys it asks for more (`PreKeysLow`), and the app
  uploads 50 new ones. Before, the 100 keys of a connection were never
  replenished, although the README said they were
- **Voice, video, screen audio and positions name their sender inside the
  encryption.** The media AAD now carries the sender's session id, so a relay
  that rewrites the header can no longer make one member's voice play as
  another's
- Private keys in PEM files are read with `rustls-pki-types`; the unmaintained
  `rustls-pemfile` is gone. `rustls-webpki` 0.103.16 and `webpki-roots` 1.0.10
  fix RUSTSEC-2026-0382 and RUSTSEC-2026-0381
- Protocol version 12: a 0.12 client and a 1.0 relay do not talk to each other
- Accounts made with 0.12 keep working: a test opens a vault, a log key, a
  kept message and a safety number written by 0.12.0 with the new code

### Passwords

- **Change your password** under *Your account → Password: Change*. It needs
  the current one, and a code when two-factor codes are on. The vault's
  password slot is wrapped for the new one in the same step, and put back if
  the change fails, so the vault always opens with the password that signs in
- **Forgot your password?** in the connect dialog sets a new one with the
  recovery key (and a code, when codes are on), then signs in with it. The
  recovery key opens the vault on the device; the relay checks a signature by
  the account's identity, which only the recovery key could have opened, and
  hands out nothing a password could be guessed against. Accounts made with
  0.12 can be reset too. Either way every other device is signed out and every
  remembered device forgotten; this one is remembered again at once. Nothing
  changes for the people who pinned your identity
- **The browser checks the relay id too.** Like the app, it remembers which id
  each server named and refuses a server that claims another's, before
  anything of the password goes out. In the browser, a page also warns when
  you sign in to an account on a server other than the one that served it:
  that page handles both
- The browser stretches passwords with WebCrypto: about eight times faster on a
  phone (0.4 s instead of 3 s per sign-in). An account's identity key no
  longer passes through the page's JavaScript
- Account prompts for one server no longer replace another server's sign-in
  waiting for its code, and each names the server it is for

### Bans

- **Bans outlast a restart.** With accounts they are kept in the database,
  which holds a keyed hash of a banned address, never the address; without
  accounts in `bans.json` (readable by the server's user only) next to
  `channels.json`. "Ban until restart" is now "Ban for good"
- **Account bans.** *Ban the account too* (on by default for someone signed in
  to an account) keeps the account out from any address, and an admin can ban
  an account by name, online or not, from *Active bans*
- An address ban covers an IPv6 /64, not one address. Accounts holding a role
  get past an address ban once they have signed in, so a moderator behind a
  shared address is not locked out with whoever was banned there
- The ban list shows each ban's name (the account's, or the name used from
  that address), reason, who banned and how long it has left; never an
  address. Unban lifts a ban by its entry
- `voipc-server ban list | add --account NAME | add --ip ADDR | remove ID`
  (`--reason`, `--days`); a running server reads changes within five minutes
- **Channel passwords from `channels.json` are hashed with Argon2id**, salted,
  instead of unsalted SHA-256. Existing `sha256:` hashes keep working (also
  when written in upper case); put the password back as `"password"` to move a
  channel to the new hash. The check runs outside the channel lock, two at a
  time

### Deleting, and leaving

- **Leaving a text channel ends its stored log for you.** The relay takes you
  out of it (a modified app cannot stay a reader), and every writer's next
  message there is under a new key; what you already have stays. Moving
  between voice channels keeps their logs, and *Stop keeping this channel's
  messages for me* ends one there
- **Delete what you kept.** In a conversation, the bin offers *Clear here, and
  delete what I wrote from the server's copy*: your messages there go from the
  server, and a signed tombstone asks the other readers' devices to drop their
  copies. *Your account → Messages you kept here: Delete* removes them
  everywhere
- **Delete your account** under *Your account → Delete account…*, with the
  name, the password and a code when codes are on. Its vault, kept messages,
  keys, memberships, sessions and devices go; the name is free again, and
  people who knew the old account are told the name is another account now.
  The last admin is refused. The app forgets the account's remembered device
  and the server's account id
- A cleared direct conversation stays cleared when its stored log is fetched
  again, as a channel already did, and entries already read are never
  re-offered
- *Settings → Remembered accounts* lists the accounts this device signs in to
  without a password, to forget one or all
- The accounts database (SQLite) overwrites deleted rows where that costs no
  extra I/O (`secure_delete`), with l4f-accounts v0.10.0

### Sound and picture

- **Echo cancellation on the desktop.** The microphone now runs through WebRTC's
  echo canceller (AEC3, in the pure-Rust `sonora` port) with automatic gain
  control, fed with exactly what the app plays. On loudspeakers the others no
  longer hear themselves: 47 dB of echo removed in the test scene, for 0.6 % of
  one core. Android uses the phone's own canceller
- **No more clipping in the mix.** A limiter replaces the hard clamp on the
  output, in the app and in the browser: two loud talkers, or one at 200 %,
  no longer buzz. The microphone's gain no longer clips before noise
  suppression
- Voice activation also asks RNNoise whether a frame is speech, so typing and
  fans stop opening the microphone
- Dropping a frame to catch up a late stream fades over 2.5 ms instead of
  cutting, which clicked
- Devices that do not run at 48 kHz (common on Windows) are resampled with a
  windowed-sinc filter: a 10 kHz tone went from −20 dB to −119 dB of
  distortion
- **Shared screens show their true colours.** Black was grey (16) and white
  dimmed (236) on every desktop viewer, and browsers shifted greens and reds of
  shares from the app. Streams now say which colours they carry, and viewers
  honour it. Only the frame that is shown is converted
- A viewer whose decoder falls behind the stream still shows pictures: it
  draws at least every 8 frames instead of decoding the whole queue first
- The desktop viewer's picture is sharper on text (JPEG quality 90 instead of
  70: +6 dB). Screens shared at a smaller size are scaled with a bicubic filter
  (+12 dB on text)
- NVIDIA encoders no longer pad a still screen to the full rate: a still
  1080p screen at 5 Mbit/s now costs 1.4 Mbit/s, with no filler sent to every
  viewer
- The software encoder changes its rate without sending a keyframe into a
  link that just lost packets, and is a little sharper at the lowest quality
  (preset `superfast`). The browser sharer no longer sends a keyframe on a
  quality change, and asks for detail over motion
- Updated nnnoiseless (0.5) and ringbuf (0.5), which clears two advisories;
  an unaligned screen-audio buffer is no longer read through a cast

### Browser voice

- **A lost packet no longer plays as silence in the browser.** The browser now
  decodes voice inside its audio thread with a pure-Rust Opus decoder
  (rusty-opus, as WebAssembly), packet by packet as they play: a lost frame is
  rebuilt from the next packet's in-band FEC, or concealed, as the app does,
  and a packet that arrives out of order no longer reaches the decoder out of
  order. WebCodecs stays as the fallback. The decoder was fuzzed before it
  shipped (`fuzz/`, target `opus_decode`)

### Desktop updates

- **The Windows installer and the Linux AppImage update themselves.** VoIPC
  looks for a new release a little after it starts and once a day, says so
  when there is one, and installs it from Settings, Updates, with one click
  that restarts the app. Never during a call: the button waits until you
  leave voice
- An update is installed only if it is signed with the VoIPC release key
  built into the app, for exactly the version the release says it is, and is
  newer than the running one. The app's page cannot point the updater
  anywhere else; only the app itself talks to it
- A server that refuses this app for an older version makes it look for an
  update at once, and the connect dialog offers "Update VoIPC" when the update
  speaks that server's version
- "Check for updates" in Settings, on by default: each check asks GitHub for
  the newest release, so GitHub sees your address and this version. Release
  candidates follow the release candidates, then the final release
- The .deb (updated by its package manager), an AppImage in a folder you
  cannot write to, Android and the browser keep the download page

### Android

- **The microphone keeps working with the screen locked.** The voice service
  now runs as a microphone service, which Android 11 and later require; before,
  a locked phone sent silence without any error
- **No more echo from the loudspeaker.** The microphone uses Android's voice
  call processing (echo canceller included), and the call stays in
  communication mode with the speaker chosen as its device. Before, the app
  never got that mode at all (a missing permission), and the raw microphone
  sent the other speakers' voices back to them. The input gain slider now works
  on Android
- The microphone is asked for when you first join voice, not at every start, so
  a refusal is shown where it matters
- Capture and playback reopen by themselves when Android moves the audio route
  (the call mode, a headset); before, both stayed silent
- The app's data is no longer included in Android backups or device
  transfers: the chat archive holds this device's account secrets
- The voice service is not restarted on its own after the app was killed, and
  it holds one wake lock rather than one per channel switch
- The app's bridge to Android is installed before the page loads, not by a
  timer that a slow start could beat
- Shared screens are decoded for display with libjpeg-turbo straight from
  YUV, as on the desktop, and the decoder is asked for low latency: a 1080p
  share from a browser draws at about 14 frames a second on a Galaxy A12. The
  unused file provider is gone

### The game SDK and the desktop app

- **Only real game runtimes may drive the game SDK.** `https://cfx-nui-` must
  be followed by a resource name and nothing else. Before, any internet page on
  a host named like `cfx-nui-x.example` counted as FiveM: it could move the
  player into a voice channel and, where they had allowed it, hold their
  push-to-talk down. alt:V (`http://resource`) and RAGE:MP (`http://package`)
  are now matched by the origin their pages really send, so they work without
  configuration
- **The player's own move wins.** Once they leave the game's channel
  themselves (another channel, *Leave voice*, or voice on another server), a
  game can no longer pull them back by sending `hello` again. It is told
  `player_left`, and `state: returned` when they go back by hand
- **Every SDK error has a stable `code`**, listed in docs/SDK.md; mods should
  match it, not the English. A message type VoIPC does not know is answered
  with `unknown_type` and no longer counts toward closing the socket
- **A `hello` that VoIPC will not act on gets one answer, `wrong_server`**,
  whether the server, the channel or the 18+ consent was the reason. A page can
  no longer map which servers and channels the player has. The player sees the
  reason in a notification
- The SDK's and MumbleLink's pure rules moved to `voipc-audio::game`, where
  they can be fuzzed
- **Settings that let others do more are confirmed in a window of the app's
  own**, which a page can neither draw nor answer: a new SDK origin, letting a
  game broadcast the position or press push-to-talk, a saved server switched to
  self-signed, and forgetting a pinned certificate. On Linux that window needs
  `zenity`; without it the change is refused. Paths on another computer
  (`\\host\share`) are refused for the chat history and notification sounds
- A server that sends more than 1000 control messages a second (5000 at once)
  is disconnected with "This server is flooding the app", before the window
  freezes
- Stopping the microphone or a screen capture no longer holds every other
  command, the game SDK and push-to-talk for up to 2 seconds while the device
  closes
- Linux push-to-talk: a key release lost with an unplugged keyboard, or during
  the 30-second device re-scan, no longer leaves the microphone open. On Wayland
  without access to the input devices, the app now says that push-to-talk works
  only while its window has focus
- Quitting, from the tray or by closing the window, saves the last seconds of
  chat first
- A message that waited a minute for an encryption session or a channel key
  and was then dropped now says "Not delivered" in its conversation (desktop
  and browser). It used to vanish after showing as sent
- The screen-share pop-out is opened by the app; the page lost its permission
  to create windows
- MumbleLink follows a game that recreates its link file
- A port typed into the host field (`example.com:1234`) is used as the port.
  Before, it became part of the host name and failed as a DNS error. A bare
  IPv6 address without brackets is refused instead of being split at a guess

### The interface

- **Usable from the keyboard and with a screen reader.** Every dialog is now a
  real modal: it is announced by its title, focus moves into it, Tab stays
  inside it, Escape closes it wherever cancelling is safe, and focus goes back
  to what opened it. Toasts are read out, errors as alerts. Icon-only buttons
  have names, and mute, deafen, noise suppression and the speaker say whether
  they are on. A channel row's leave and settings controls are buttons of
  their own that Tab reaches (they were unreachable spans inside the row's
  button), and the share picker's labels belong to their selects
- Toasts fit a phone screen: long text, such as a certificate warning, wraps
  instead of running off the edge
- The success and warning colours follow the palette, and the contrast test
  covers them
- The microphone test and the device lists each have one owner: the setup
  wizard, Settings and the mixer no longer keep copies that could disagree
- Chat history is not written out while it is turned off or locked
- A direct conversation stays one conversation when the other person comes
  back with a new session
- A web client served on port 443 fills in 443, not 9987
- Notification text is escaped only where the desktop shows markup (Linux).
  The browser asks for permission from a click (Settings, "Allow
  notifications") instead of on page load
- For developers: `svelte-check` is pinned in `client/package.json` and
  reports 0 errors and 0 warnings, so CI can hold both at zero. In runes mode
  a `svelte-ignore` comment only reads codes separated by commas: most of the
  old comments silenced only their first code, and the warnings they hid are
  fixed now instead of ignored

### Relay hardening

- **Connections that never sign in can no longer lock people out.** Page
  loads, handshakes and sign-ins in progress have a pool of their own: 16 per
  address, 32 per IPv6 /48, 1024 in all. A signed-in session moves to the main
  pool. Before, five addresses holding idle TLS connections filled every slot,
  and nobody new could join. Page connections now close after 30 s
- **Stalled sign-ins hold nothing.** A sign-in waiting for its client, or for
  a person typing a code, no longer keeps one of the permits that pay for the
  relay's own password and database work. Reconnects are spread out, so a
  relay restart no longer brings every client back in the same second
- **Kept messages cannot fill the database.** Account requests have their
  own budget (10 a second), a writer starts at most 60 new keys per hour in a
  conversation, the keys count against the quota, and each key handover is
  one transaction. A reader's fetch gives every writer a fair share of the
  newest keys, so one member can no longer push the others' out
- **Tokens.** An admin or game token shorter than 16 characters stops the
  start. Wrong tokens count against the address, across reconnects and on the
  HTTP door as well (10, then one per 90 s). A guest on a relay with accounts
  gets the same answer for a right and a wrong admin token
- A password set at runtime on a channel from `channels.json` now lets in
  whoever types it (it locked everybody out)
- Numbers in `server.toml` that would leave the relay running but broken
  (`quota_mb = 0`, `retention_days = 0`, `max_users = 0`) stop the start, and
  so does a `channels.json` too big for one channel list. A sign-up whose vault
  could not be stored fails instead of making an account that cannot be opened
  elsewhere
- The relay stops cleanly on SIGTERM too (`docker stop`, systemd), telling its
  clients first
- `voipc-server health` (for container health checks) and
  `voipc-server cert fingerprint`. The start log prints the certificate's
  fingerprint, and the app shows the fingerprint it pinned when it first meets
  a self-signed server, to compare
- **The relay's log keeps less.** Connection addresses and user names are only
  logged at `debug`; refusals a stranger can repeat no longer write a warning
  each. Admin bans keep their address in the log
- A remembered device alone can no longer replace an account's identity key;
  that needs the password. A panic in a connection's task cleans its session up
  instead of leaving a ghost until restart. Two sign-ins of one account that
  finish together no longer both stay connected. The server re-checks that it
  has room after a long sign-in. Database backups and `channels.json` copies are
  private from the moment they are made. The web page's CSP adds `base-uri` and
  `form-action`

### The 1.x rules: versions and data that is never overwritten

- **Protocol match only.** A relay admits any app that speaks its protocol,
  whatever the app's own version. A refusal now says which side has to
  update, and the connect dialog shows it: in the browser with a reload (or the
  other server's own page), in the app with the download address, and for an
  older server with "tell its operator". A 0.12 app still gets a refusal it
  can show
- **The wire format is pinned.** A test records every message's layout per
  protocol version and fails if it changes without a version bump. The bytes
  that tell another version to update are fixed for ever
- **`server.toml` refuses unknown keys**, so a typo stops the start instead of
  quietly keeping a default. `web_port`, gone since 0.5.0, is still accepted.
  Rewriting `channels.json` (when it hashes a password) keeps keys this
  version does not know
- **A chat history this version cannot open is never replaced.** A file saved
  by a newer VoIPC, or a damaged one, used to look like "no history yet", and
  the setup then offered to create a new one over it. Now the setup says what
  it is and offers to keep it aside. The history format is version 5; the
  first time 1.0 opens an older one it keeps a copy of it
  (`chat_history.bin.v4`)
- **Vault items name their format and count their saves.** A device that
  cannot read an item — damaged, saved by a newer VoIPC, older than it saw
  before, or missing after it saw one — leaves it alone and warns, instead of
  saving an empty one over it. A server could otherwise wipe every pin of an
  account this way
- A name first met as an account that turns up as a guest is a warning, as a
  changed key is. A pin that another device's copy changes is reported
- A message or a history hand-off from a newer VoIPC shows as a placeholder
  instead of raw JSON, and is never acted on
- **The certificate pin file fails closed.** One that does not read is kept,
  and self-signed servers are refused until "Forget pinned certificate"
  starts the list over; the previous file is kept as `tofu_pins.json.bak` on
  every save. When the QUIC and TCP attempts race, only the attempt that
  carries the session is pinned
- **Desktop files are private.** The data folder is made readable by its
  user only, every file is written 0600, and there is no longer a fallback
  into a shared temporary folder. A `settings.json` that does not read is kept
  as `settings.json.unreadable-<time>`, unknown keys survive a save, a newer
  format is not saved over, and settings that would not load again are not
  written. The browser keeps unreadable settings the same way
- Voice that cannot leave within about a second is dropped, oldest first,
  instead of a backlog of up to 1 MiB bursting out after a stall

### What 1.0 claims

- README and docs/ACCOUNTS.md now say what the code holds: PQXDH and SPQR
  instead of X3DH; pre-keys refilled; the sender inside the media AAD; a
  sender stopping (not rotating) after 2³²−1000 packets; no media key on the
  server; the vault guessable offline at 600,000 PBKDF2 rounds a guess, which
  is what a long, unique password protects; most secrets, not all, wiped from
  memory; the first contact with a self-signed server trusted blindly unless
  the fingerprint is compared; what the relay logs at which level
- **docs/THREAT-MODEL.md**: what a relay, a channel member, someone with the
  disk and a hostile page can and cannot do, and the code and tests that hold
  each part

### Releases you can check

- **Every release file can be checked.** A release carries `SHA256SUMS` and a
  GitHub build attestation for every file, so `gh attestation verify` proves it
  was built by this repository's workflow from the tagged commit. SECURITY.md
  shows how
- **The relay as a container image**, `ghcr.io/luki4fun/voipc-server`. It is
  built from the release's own attested server binary, runs as a non-root
  user, and checks itself with `voipc-server health`
- **Release candidates** (`1.0.0-rc.1`, …) are pre-releases: never "latest",
  so neither the stable updater nor the download links pick them up. They ship
  no `.deb`, because dpkg would sort the final release below them
- The Android APK is built without the signing key on the machine, then signed
  in a separate step that needs a reviewer's approval and fails unless the
  certificate is the one every earlier VoIPC APK had. The desktop updates are
  signed in the same step
- **Pinned supply chain.**
  - Every CI action is pinned to a commit, and every build first checks the
    lockfiles.
  - The Windows FFmpeg is a fixed build checked against its SHA-256, instead
    of whatever was newest that day.
  - The Gradle download is checked against its checksum.
  - The browser build no longer uses wasm-pack, which fetched binaries
    unchecked; `npm audit` now reports nothing.
- The release notes name the exact FFmpeg and libsignal builds in the
  binaries, with links to their source
- The static server, the web bundle and its WebAssembly build to the same
  bytes from the same commit; a nightly job rebuilds them and compares
- CI also compiles the Windows and Android apps on every pull request. It runs
  the browser tests with UDP blocked, where both browsers must fall back to
  TCP on their own, and on a lossy, jittery link (report only for now)
- `npm run release` builds the web bundle and the server on this machine;
  the Docker build it used to run was broken and is gone

### Fuzzing and upgrade tests

- **Fuzzing.** Every parser that takes bytes from the relay, another member,
  a game mod or the network is fuzzed nightly, 13 targets in all:
  - messages, media packets, video reassembly, the TCP fallback's WebSocket;
  - kept messages, vaults, keys;
  - the jitter buffer, both Opus decoders;
  - the game SDK, the browser's media parsers.

  An input that ever crashed one is kept and replayed by the normal tests
- **What 0.12 left behind still opens.** Files written by 0.12.0's own code
  are kept as test fixtures and checked on every build:
  - a desktop chat history, settings and certificate pins;
  - an accounts database: signed into, and its kept messages read;
  - every channel preset;
  - the documented `server.toml`;
  - a browser's settings.

  A shipped database migration can no longer be edited by mistake

### Documents

- `docs/COMPATIBILITY.md`: what every 1.x release keeps working (wire
  protocol, game SDK, server configuration, stored data, security claims,
  release files), and the test that catches a break
- `SECURITY.md`: how to report a vulnerability, which versions get fixes (the
  newest 1.x minor, and the one before it for 30 days), and how to verify a
  download
- `docs/OPERATING.md`: running a relay, covering:
  - a hardened systemd unit;
  - TLS renewal, backups (kept for at most 30 days) and upgrades with a
    rollback;
  - logs and the container image.

### The quality bar

- **One Rust for everyone.** `rust-toolchain.toml` pins 1.99.1, with clippy
  and rustfmt; rustup installs it on the first build.
- **CI now fails a change** that is not formatted, has a clippy warning, has a
  TypeScript or Svelte error or warning, or brings in a crate whose licence or
  source is not allowed. A new security advisory shows on every push and
  blocks a release.
- **The whole tree went through rustfmt once.** Apart from that, the clippy
  fixes are small:
  - a documentation comment had been attached to the wrong function;
  - deprecated atomics calls replaced;
  - long thread entry points allowed by name.
- **Two advisories fixed in the lockfiles:**
  - `ctutils` 0.4.5 (RUSTSEC-2026-0385, non-constant-time comparisons, under
    libsignal);
  - `tokio` 1.53.3 (RUSTSEC-2026-0386).

## [0.12.0] - 2026-10-20

Accounts, if a server wants them: a name that stays yours, an identity other
people can check, and end-to-end-encrypted copies of your messages that wait
for you while you are away. Plus eleven ready-made channel layouts, and
announcement, slow-mode and 18+ channels. A server without `[accounts]` in its
`server.toml` runs as before. Protocol version 11: a server still admits only a
client of its own version, so update both together.

### Added — accounts and kept messages (opt-in)

- **Accounts, if the server wants them.** `[accounts] mode = "optional"` or
  `"required"` in `server.toml` (default `off`, which opens no database at all).
  SQLite or Postgres, picked by the `database` URL. An account's name is
  reserved: guests keep their `#tag` and cannot take it. See
  [docs/ACCOUNTS.md](docs/ACCOUNTS.md)
- **Setting them up.** `[accounts]` also takes `registration`, `cloud` (on by
  default: members may keep copies), `retention_days` (365), `quota_mb` (50)
  and `key_file`. The key file is made at the first start and seals every
  two-factor secret: back it up with the database, and give both full paths. A
  server refuses to start with another key; `VOIPC_ACCOUNTS_KEY` stands in for
  the file. `--accounts` and `--database` set the mode and the database on the
  command line, and an unknown key in `[accounts]` stops the start
- **One password and a recovery key.** The app derives the secret the server
  checks and the key to the account's vault from the password, which never
  leaves the device. A device signed in once with the password is remembered
  and signs in without it after that. Signing in on another device ends the
  older session
- **Lasting identities.** An account keeps its identity key in its vault. Other
  people pin it the first time, together with the account behind the name, and
  are told when either changes — whether the key came in a bundle or in a
  session the other side opened, and whether or not they are online. They can
  compare a safety number under *Verify identity*. Between accounts this
  narrows the gap the 0.5.0 review left open, a server swapping keys, to the
  first meeting, and comparing safety numbers closes that too
- **Roles with two-factor codes.** Admin and moderator are account roles, and
  both need authenticator codes before their rights apply. The admin token
  makes the first admin once, then is refused (and is no longer printed once
  an admin exists). Moderators can kick, ban and change any channel's
  settings; they cannot kick or ban an admin or another moderator (a channel's
  creator still kicks anyone out of their own channel), and the ban list, with
  its addresses, stays with admins
- **Kept messages.** Each member chooses once, at their first connect, whether
  to keep end-to-end-encrypted copies of their messages on the server. Kept
  messages follow you to other devices, and what people wrote while you were
  away waits for you: in direct messages, and in channels from `channels.json`
  that are neither anonymous nor hide their members. The server learns who
  wrote where, when, how long each message is and when its copy may go, never
  the text and never a key. Copies are signed, so the people they are for can
  prove who wrote them, and they have no forward secrecy: whoever later gets
  into an account reads what that account could read. The same switch as
  *Share recent channel chat with newcomers*, on by default, decides whether
  people who join later read what you kept there before. Every account that
  gets a key to your messages is named in the channel as it happens. A kept
  copy follows the channel's rules as a post does: announce, slow mode, and
  being in the channel
- **Sign-up** is `open` (a proof-of-work puzzle in the app), `invite` (the
  default) or `closed`. `voipc-server admin invite [--for <name>] [--days N]`
  prints a code
- **Server commands:** `admin grant <name> admin|moderator`,
  `admin revoke <name> admin|moderator`, `admin reset-2fa <name>`,
  `admin invite` and `db backup <path>`. Give them the server's own config,
  before the command: `voipc-server -c server.toml admin invite`. A running
  server picks up what they change within five minutes
- **`uid` in `channels.json`** keeps a channel's log across a rename. Without
  it, the log follows the channel's name
- Protocol version 11; the desktop chat archive is version 4

### Known limits — accounts

- An account's password cannot be changed yet, and a forgotten one cannot be
  reset. A remembered device still signs in; without one, a lost password
  loses the account. The recovery key shown at sign-up is for the version that
  adds the reset
- Roles, invites and two-factor resets are on the server's command line only;
  there is no admin dialog for them in the app yet
- Bans still go by address and live in memory; there are no account bans
- Copies already on the server cannot be deleted from the app yet: turning
  copies off stops new ones, and the rest expire
- Leaving a channel does not leave its kept copies: a reader stays one until
  they are kicked from the channel or its password changes
- A direct message to somebody away works only in a conversation the app
  already has with them; one with an account that has not been online since
  you connected cannot be started yet
- The browser keeps no chat between visits beyond the server's copies
- What a server that turns hostile can still do — drop or roll back what it
  keeps, decide who is listed as a member, meet you first, and in the browser
  serve a page that reads what you type and uses what the browser keeps for
  your account — is listed in docs/ACCOUNTS.md. Use a password there that you
  use on no other server; the desktop app refuses a server that claims another
  server's account id

### Added — channel presets and options

- **Channel presets.** `voipc-server channels presets` lists eleven ready-made
  layouts — starter, gaming, role-play with an in-game proximity channel, MMO
  guild, shooter/MOBA, tabletop, study, LAN party, Slack-style project, family,
  and creator community — and `voipc-server channels init <preset>` writes one
  to `channels.json`. No preset ships a password: every locked channel gets a
  fresh one, printed once, and the file keeps only its hash. A layout that
  needs server settings (a `game_token` for role-play) gets a
  `server_settings.json` when there is none; an existing one is left alone and
  `init` prints what to put in it. `init --force` keeps every earlier file
  (`channels.json.bak`, `.bak.2`, …, readable by the server's user only)
- **Announcement channels** (`announce`, text channels only): only the
  channel's managers — admins, moderators, and the creator of a user-made
  channel — may post, and the server refuses everybody else's messages
- **Slow mode** (`slow_mode_secs`, up to 6 hours): one post per interval per
  member, held to by the server; managers are exempt. The chat shows the
  countdown instead of letting a message be sent and refused
- **18+ channels** (`nsfw`): the app asks once per server before joining or
  showing one, and never joins one by itself — nor does a game through the
  SDK's `hello`, or a reconnect, before that yes. The server only carries the
  flag — a password is still what keeps people out
- All three are in `channels.json` and in the channel's gear dialog. The
  sidebars mark announcement and 18+ channels, and the chat header shows slow
  mode. Protocol version 11

### Changed

- `channels.json` (password hashes) and a preset's `server_settings.json`
  (game token) are written readable by the server's user only, through a new
  temporary file each time

### Fixed

- Channel names made in the app are compared ignoring case, as `channels.json`
  already was, so nobody can make an `Announcements` next to `announcements`
- A channel-settings change the server refused partway — making a text channel
  anonymous along with other options — no longer leaves the other options
  changed with nobody told

## [0.11.1] - 2026-10-17

A review of the whole app, and what it found: a microphone that could stay on
after a quick push-to-talk, a self-test anybody could start with a link, a
certificate pin a stranger could plant, and a share size nobody checked.
Protocol version 10, unchanged. A server still admits only a client of its own
version, so update both together.

### Fixed — the microphone

- **A quick tap of push-to-talk could leave the microphone on.** The release
  could arrive while the microphone was still opening, find nothing to close,
  and the microphone opened afterwards with no key held. The window's keys and
  the system-wide hotkeys now both close it the moment it is open
- **In a browser, switching windows while holding push-to-talk left the
  microphone on**: the release went to the other window. Leaving the window
  now counts as letting go
- **Voice activation and always-on stayed silent after unmuting** if you had
  joined while muted
- **"Hold modifier to talk" now works for the system-wide hotkeys too.**
  Releasing the trigger key keeps you talking while the modifier is held, as
  the setting says and the window's own keys already did
- Closing the settings, the mixer or the audio setup while a microphone or
  spatial test was still starting left the test running, with nothing on
  screen to stop it

### Fixed — everything else

- **Stopping a screen share on Linux left the desktop's "sharing" indicator
  on**: the portal session was never closed
- **Disconnecting could hang for ever on a stuck audio or capture device**,
  and every reconnect to that server with it
- **The chat jumped to its newest message whenever anybody wrote, anywhere**,
  on any server, pulling you out of the history you were reading. It follows
  only the conversation on screen now, and only when you are at its end
- A busy channel's chat was saved only once it went quiet for two seconds. It
  is now saved at least every ten
- A failed change to position sharing left its checkbox showing the wrong state
- A restarted share no longer shows a negative frame rate or bitrate
- At most eight notifications are shown, and a security warning that repeats
  is shown once
- In a browser: the output test could not be started again after one failed
  attempt; a double click on Watch leaked a decoder and a timer; switching the
  microphone while pressing push-to-talk could leave a second capture open; and
  leaving a server could drop its goodbye

### Security

- **rustls 0.23.46.** Four advisories against 0.23.45 were published on
  2026-10-14. The worst, rated medium, is TLS secrets in its debug output
- **The browser client no longer ships its built-in self-test.** For a page
  opened with `?selftest` it connects, joins a channel, writes in it and opens
  the microphone, all with nothing on screen. A link to your own server could
  do that to anybody who had allowed it the microphone. It is now in test
  builds only: `VOIPC_SELFTEST=1 npm run web`
- **A self-signed certificate is pinned only once the connection proves it.**
  On a first connection the certificate was remembered before the handshake
  had shown that the server holds its key. Anybody on the path could get theirs
  pinned instead, and the real server was then refused as "fingerprint changed"
- **A viewer decodes a share of at most 4096×4096.** The size came from the
  sharer's own stream, and one crafted keyframe could make every viewer
  allocate gigabytes
- **Accepting an invite nobody sent no longer tells the channel's creator that
  you accepted.** Any user could make any creator see it
- **Invites cost what a poke costs.** Each one raises a popup, and a creator
  could send fifty a second
- **Watching somebody who is not sharing no longer stops the stream you are
  watching.** Nor does it let you send that person keyframe requests and loss
  reports any more
- **The desktop mixer holds at most 256 voices.** The sender id in a media
  header is not covered by the encryption, so a malicious server could turn one
  packet into a new decoder per id, without end
- **MumbleLink reads only a regular file of your own in `/dev/shm`.** Another
  user of the same machine could leave a pipe there under your name, which
  blocked the app, or a file of their own that fed it positions
- **Android's hardware decoder checks the sizes and buffer bounds the codec
  reports**, and passes its errors on, so the viewer asks for a keyframe
  instead of staying blank
- Guards against panics on odd frame sizes and strides, a zero jitter delay,
  pre-key ids at the end of their range, and chat history that is not a list

### Performance

- A missing media key logged a line per packet: fifty a second per speaker,
  after every join. Now at most one a second
- Unlocking or creating the chat history no longer stalls the app for half a
  second
- Voice activation no longer redraws every member list fifteen times a second
- A full chat no longer rebuilds all 500 rows for each new message
- Fewer copies per packet in the media encryption, and one video scaler per
  stream instead of one per frame
- At most four notification sounds play at once

## [0.11.0] - 2026-10-11

Whoever shares a screen now sees what they are sending, and a share no longer
costs you the conversation: the chat docks beside the stream or under it. Plus
member rows that open their menu on an ordinary click, and a way in over TCP
for servers whose UDP is blocked. Protocol version 10, unchanged — the TCP
fallback carries the same messages — but the server changed for it, and a
server still admits only a client of its own version, so update both together.

### Added — see what you share

The server sends a share to its viewers only, so the person sharing never saw
it. Now a small preview sits in the corner while you share, labelled with how
many people are watching.

- **It works before anybody watches.** That is when it matters: check that you
  picked the right window before somebody else sees it. Until the first viewer
  arrives the desktop client captures for the preview alone — nothing is
  encoded or sent, video or screen audio
- **It shows the stream as it goes out**: the size and scaling of the
  resolution you picked, about ten frames a second. The browser shows the
  capture itself
- **Enlarge it** into the stream view, chat and all; the shrink button puts it
  back (Escape too, in the modern layout). The ✕ hides it, and stays hidden for later shares; the
  eye next to Stop brings it back
- Clicking LIVE on your own row opens the enlarged preview

### Added — the stream and the chat at once

The modern layout opened a share over the whole window, chat included. The
viewer's header now has a chat button.

- **Beside or under the stream**, switched with the button next to it. Drag the
  edge between them to size the chat; a double click puts it back. Open or not,
  where and how big are remembered per layout
- **A dot on the chat button** when somebody writes while the chat is hidden
- In a narrow window, and on a phone, the chat always goes under the stream
- The classic layout gets the same view. It shows the chat under the stream by
  default, as before, and that can now be dragged and moved beside it too
- Your own preview, enlarged, works the same way

### Added — one click to watch

LIVE in the channel list, the ▶ on a Live row in the member list and the screen
icon in the classic list start watching straight away; the menu is no longer
the only way in.

### Added — a TCP fallback for servers whose UDP is blocked

Every client has connected over QUIC, which is UDP, since 0.5. Where a
provider's firewall or anti-DDoS filter drops UDP, the page still loaded but
nobody got in: every connect timed out. A server can now carry the whole
session over TCP as well, on the port its page already uses — no second port
to open.

- **Opt-in on the server**: `tcp_fallback = true` in `server.toml`, or
  `--tcp-fallback`. Left off, nothing changes. `tools/udp-diag.sh` shows where
  the UDP packets die, for when opening the port is an option after all
- **Clients fall back by themselves.** QUIC gets two seconds to connect, then a
  WebSocket on the server's TLS port joins the race, and whichever connects
  first carries the session: control, voice, screen audio and video, relayed
  exactly as over QUIC, so people on QUIC and on TCP share a room. The status
  bar says **· TCP** while it is in use
- **Voice goes first.** One TCP stream waits for every lost packet, so the
  tunnel sends voice ahead of control and control ahead of video, keeps what
  the kernel holds back short, and drops voice rather than queueing it late. A
  share steps down when the link cannot carry it, as it does over QUIC
- **When neither gets through**, the error names both reasons — "this server
  has no TCP fallback" among them — instead of a bare timeout
- **The same rules hold**: the tunnel takes one of the connection slots a QUIC
  session would, bans and the per-address limits apply, and every packet
  passes the same checks and rate limits
- The desktop and Android clients dial the fallback on the port they were
  given, so it needs `tcp_port` and `udp_port` to be the same, which is the
  default
- A browser without WebTransport can now get in through the fallback, where
  the server has it on (WebCodecs is still needed)

### Changed — a click on a member opens their menu

- **A left click opens the member menu**, as a right click does. On a phone
  that is a tap, where the ⋮ button only appeared on hover
- **The pointer says so**: rows with a menu show the hand. Your own row has no
  menu and does not
- **And from the keyboard**: rows can be reached with Tab and opened with Enter
  or Space

### Fixed

- **A source switch let one viewer's lost frames lower the share for
  everybody.** Switching what you share reset the viewer count the quality
  ladder compares loss reports against, so until somebody joined or left, a
  single viewer on a bad link counted as a majority. The count no longer lives
  in that tally
- **A crash while the chat history was being saved could lose all of it.** The
  encrypted history file was rewritten in place, and a file cut off half way
  cannot be decrypted at all. It is now written beside the old one and swapped
  in whole; the remembered server certificates are saved the same way
- **Screen capture that stopped by itself could not be started again** until
  the share was stopped: a new viewer, or the preview, found it "already
  running"

### Security — a review before the release

- **On Android 8 to 12, any installed app could unmute you.** The buttons in
  VoIPC's notification — mute, deafen, disconnect — reach the app as a
  broadcast, and below Android 13 the app accepted that broadcast from
  anybody. Mute is a toggle, so another app could switch a muted microphone
  back on. Only VoIPC's own notification can send them now
- **The browser client can no longer be put inside another page.** A site
  embedding it could lend it the microphone and screen capture and steer the
  clicks — onto Join or Share. Browsers now refuse to show it in a frame
- **A handful of addresses could lock everybody out.** A browser's page
  connection stays open with nothing on it after the page loaded, and it holds
  one of the connection slots a voice session needs too; idle ones from a few
  addresses could take them all. A page connection now closes after a minute
  — browsers open a new one for their next request without anybody noticing
- **Names can no longer hide characters.** User and channel names refused
  control characters only, so "admin" with a zero-width space after it passed
  for "admin", and a right-to-left override turned a name around. Invisible
  and direction-changing characters are refused now. A server whose
  `channels.json` names a channel with one of them says so at start instead
  of starting
- **Dependencies brought up to date**, among them rustls 0.23.45 for a TLS 1.3
  handshake flaw (RUSTSEC-2026-0285) on the page port, the tunnel and QUIC,
  Tauri 2.12 and Svelte 5.57
- **The README is plainer about what a server can still do** — swap the keys
  it relays and read along unseen, until lasting identities exist — and names
  the AGPL and GPL code the binaries are built with

## [0.10.1] - 2026-09-25

People can share a name now, and a direct message to somebody who has left
says so instead of vanishing. Protocol version 10, for the one new message that
takes: the server's answer to a direct message it had nobody to deliver to. As
always, a server admits only a client of its own version, so update both
together.

### Added — name tags

A name was unique on a server, so the second "Luki" to arrive was turned away.
A name now carries a four-digit tag, `Luki#0420`, the way Discord's used to,
and it is the name and its tag together that a server keeps unique.

- **The tag is picked in the connect dialog**, next to the name, and is random
  until you choose one. It is remembered with the rest of the connection
  details, bookmarks and the servers open at the last start included
- **A tag somebody already has on a server no longer stops you connecting.**
  The client tries again under a random one and tells you which; the tag you
  chose stays the one it asks for next time. A dropped connection coming back
  still waits for its own name, as before: what holds it for those few seconds
  is your own old session
- **The tag stays out of the way.** Member lists, chat, the mixer and the room
  show the name alone. Hovering a name shows it in full, and the right-click
  menu spells it out at the top, which is how to tell two Lukis apart
- A name saved before tags existed gets a random one at the next connect, and
  keeps it
- Direct-message history is filed under the name with its tag. Conversations
  an earlier version kept under the bare name stay in the archive, but no
  longer show up
- The game SDK's `state` carries the tagged name. Mods address players by id,
  as before, so nothing changes for them

Nothing checks that a name belongs to anybody yet; that waits for accounts. The
server still accepts a name without a tag.

### Fixed — messages to somebody who has left

A direct message to somebody who had left the server vanished. The server
dropped it without a word, and your own copy was already on screen as sent, so
you could go on writing into a conversation nobody was reading — even after
they came back, which is a new connection with a new id. The server now answers
such a message, and the conversation says **Not delivered — Luki left the
server** right under it.

A message still waiting for the two of you to set up encryption, when they
leave before that finishes, expires after a minute without a word, as before.

## [0.10.0] - 2026-09-25

The client now stays connected to several servers at once, and voice is
something you join rather than something you arrive in. Protocol version 9,
unchanged, and nothing on the server side had to change for either — but a
server still admits only a client of its own version, so update both together.

Much of the rest is voice playback — the irregular cracks people have been
hearing, which turned out to be a handful of separate faults all wearing the
same symptom. Screen sharing was then checked for the same kind of fault and had
several: a still screen that never answered a new viewer, the last frame of a
burst thrown away, recovery that trusted the wrong keyframe, and a relay that
could bank seconds of video. Plus a way to tell one client build from the next.

### Added — several servers at once

The server rail used to be a list with one live entry: its "+" disconnected
you from the server you were on, without asking, just to bring up the connect
dialog. A client now holds a connection to every server in the rail at the same
time, on the desktop, on Android and in the browser.

- **Adding a server keeps the others.** "+" opens the connect dialog over the
  app; close it and nothing changed. Clicking a server in the rail shows it;
  clicking a saved one that is not connected connects it in the background
- **Every connected server stays live**: its chat arrives, its unread count
  sits on its rail icon, its pokes and messages notify you, all while you are
  looking at another one. Right-click an icon to disconnect from that server
  alone, or to remove the bookmark
- **Voice is on one server at a time.** Joining a voice channel on one server
  leaves the one you were in on another, the way a phone call ends when you
  take the next one. The voice panel names the server whenever it is not the
  one on screen
- **The classic layout has the rail too**
- **With auto-connect on, every server that was open comes back** at the next
  start, not only the last one. A server that is down at that moment keeps
  retrying in the background rather than dropping out of the list
- **A server that drops no longer takes the window with it.** The reconnect
  overlay covers that server's pane only, so the rail and a call on another
  server stay usable while it retries

In the browser, a second server has to have a certificate the browser trusts:
there is no trust-on-first-use for a page's own connections.

### Changed — voice is something you join

Connecting used to put you in "General", which looked and behaved like a voice
channel you were standing in, with no way out of it short of disconnecting.
You now arrive in no voice channel at all, join one when you want to talk, and
leave it again with a button — in either layout — while staying on the server.

- The "General" row is gone. The people on a server who are not in any voice
  channel are listed under **Online** in the member list, so they are still a
  right-click away for a message, a poke or an admin action
- **Leaving voice closes the microphone**, however it happens. With voice
  activation on, being moved out by a channel kick used to leave the capture
  running with nothing to send it to
- On Android the call notification's button says **Leave voice**, and does
  exactly that: the servers stay connected
- Reconnecting after a dropped link still puts you back in the voice channel
  you were in — unless you joined voice on another server in the meantime

None of this is the server's doing: it still parks every arrival in its
lobby, and the client now treats that lobby as "not in voice".

### Fixed — the cracks in voice playback

None of this was the codec or the network. The playback ring — the handful of
milliseconds of audio waiting in front of the sound card — was running dry, and
a callback that finds it half full plays the half and silence for the rest. That
is the crack. It sounded patternless because it happened once per pause in
speech, and people do not pause on a schedule.

- **The mixer now runs on the output device's clock.** It used to push one 20 ms
  frame per timer tick, and a timer and a sound card drift against each other
  all day: sooner or later a tick lands late, and the device is already at the
  ring asking for audio that was not written yet. The device now says when it
  took something and the mixer refills on that, which cannot drift because there
  is no second clock left to drift against
- **How deep the cushion is kept is read off the device instead of guessed.**
  Devices differ by an order of magnitude in how much they swallow per wake-up —
  cpal's ALSA backend took 42.7 ms at a time on the machine this was found on,
  WASAPI asks for about 10 ms, Oboe for a couple of frames — so any fixed number
  is wrong somewhere. A fixed two-frame cushion measured *worse* than the bug it
  would have replaced: 23 underruns a second. It is now sized from the device's
  own recent callbacks, floored at 60 ms and capped at eight frames
- **A pause between phrases no longer empties the ring.** With nobody audible
  the mixer pushed nothing at all, so every gap between two sentences drained
  the cushion and the next burst opened by underrunning its way back up to
  depth. Quiet is now pushed like anything else. Measured on a 2 s-on / 1 s-off
  talk pattern: 2.16 underruns per second before, 0 after. This is not a latency
  change — 60 ms is the same depth the old mixer held *while* audio was flowing,
  it is just never allowed to fall out of it again
- **Starting playback, and switching output device, clicked exactly once.** A
  fresh stream's first callback asks for the device's whole buffer — 100 ms here
  against 42.7 ms in steady state — and it arrives before anything has had the
  chance to learn that, so nobody could have filled it in time. The ring is now
  handed 100 ms of silence up front rather than a hole. It drains back down to
  the normal cushion by itself, so it costs no lasting latency
- **A packet arriving a little late no longer ends the phrase.** The jitter
  buffer gave up the instant it ran dry: one delayed packet stopped playback
  dead, and the sound came back 40 ms later with a hard edge on both sides of
  the gap. Up to 60 ms of a stall is now concealed while the buffer goes on
  expecting that exact packet — so it is played when it lands, rather than being
  thrown away as a straggler — and the cushion for that speaker is left one
  frame deeper, since the link just said it needed it. Past 60 ms the speaker
  has stopped rather than stalled, and playback re-arms as it always did
- **The cushion only shrinks after a phrase that had room to spare.** Running
  dry made the adaptive delay decay, which is precisely backwards: an underrun
  is the one moment that argues for holding *more* audio, not less. It now
  decays at the end of a phrase — an end-of-transmission, or the speaker simply
  stopping, which is the only end a screen share, an always-on microphone or an
  older client ever sends — and only if every packet of that phrase landed with
  at least one frame still waiting. Senders and devices that move audio in
  bursts (ALSA hands over 42.7 ms at a time) used to run a two-frame cushion dry
  early in most phrases, grow it, shrink it again ten seconds later, and repeat
- **A stream that never pauses sheds the delay it picks up.** A screen share's
  audio, or an always-on microphone, never reaches the end of a phrase, so every
  network hiccup it rode out stayed as extra delay for good, and a sender whose
  sound card runs a little fast added more on top. Once a speaker has sat more
  than two frames above their target for a second, one frame is dropped: of the
  next two, the quieter one, and both are decoded, so the cut lands on the least
  audible 20 ms and Opus never loses its place. At most one frame a second
- **Switching output device mid-call no longer pulls everyone's speech
  forward.** The new stream's outsized first ask was counted as its appetite,
  so for two seconds the cushion was sized for 100 ms: the mixer pulled two or
  three extra frames out of every speaker's buffer at once, which is concealment
  in the middle of whoever was talking, and then left that audio parked as
  delay. The first ask is covered by the silence the stream starts with and is
  no longer counted, and a new device starts from a clean slate
- **The speaker test and the microphone monitor crackled the same way.** Both
  still pushed audio on a timer — the speaker test one 20 ms frame per 20 ms
  sleep, which always oversleeps and so always runs short of the device. The
  speaker test now tops up by how full the ring is, and the monitor drains
  everything the microphone captured on every pass. Neither counts towards the
  voice mixer's own figures any more, which they used to reset and pollute
- **The browser client rides out a short stall too, and without clicks.** It
  now bridges up to 60 ms of a late packet the way the desktop client does, and
  grows its cushion when that happened, instead of re-arming on every hiccup.
  It has no Opus decoder to conceal with, so the bridge is silence — but a lane
  that stops now fades out over 2 ms from wherever its waveform was, and fades
  back in when it resumes, where it used to step to zero and back: two clicks
  around every lost packet. It sheds standing delay by the same rule as above

### Changed — voice activation says when you stopped

Releasing push-to-talk has always sent an end-of-transmission packet. Voice
activation just stopped sending, and a sender who stops is indistinguishable
from a network that stalled.

- **A voice-activated phrase now ends the way a push-to-talk one does.** Without
  it every listener concealed its way into the silence and then sat through a
  re-arm before the next word, and a FiveM-style radio's squelch waited out the
  whole idle timeout instead of closing when the speaker actually finished. The
  packet is one every released client already understands, so this helps whoever
  is listening to you whether or not they have updated
- **The browser client sends it too**, once its encoder has handed over the
  last packet of the phrase — sent any earlier, that packet would arrive after
  the end-of-transmission and cancel it on every listener
- **A browser listener no longer loses one that lands right behind the last
  packet.** Voice is decoded off the audio thread and comes back a moment later,
  so the end-of-transmission used to reach the mixer first and be undone by the
  frame behind it. It now waits for the frames still in the decoder
- **The browser client no longer uses Opus DTX.** Chrome drops DTX's tiny
  keep-alive packets instead of sending them, which left holes in the stream
  with nothing in the sequence numbers to say so, and a listener reads a hole
  it cannot explain as a late network. The desktop client always sent its
  packets, so both are now equally continuous

### Fixed — screen sharing

The same questions, asked of video: who paces what, and what happens when
nothing arrives.

- **A viewer who joins a still screen gets a picture.** Screen capture on Linux
  and Windows only delivers a frame when something on screen changes, and a
  keyframe could only be made from a new frame, so a viewer who clicked Watch
  on a slide or a document sat on "Waiting for video stream…" until the sharer
  moved the mouse — and one who lost a frame stayed frozen the same way. The
  sharer now re-encodes its last frame when a keyframe is owed and nothing new
  came within 200 ms, and the periodic keyframe is timed rather than counted,
  since a still screen has no frames to count. The browser sharer does the same
  on Chromium, whose capture is equally quiet
- **The last frame of a burst is always the one that is shown.** Frames that
  arrived faster than the share's frame rate were thrown away on arrival, so the
  frame a scroll stopped on, or a slide flipped to while the share was stepped
  down to half rate, could be the one dropped — and on a still screen nothing
  came after it to correct the picture. The newest frame is now kept and the
  encoder paces by time, so it always encodes the one a burst ended on. On Linux
  this also stops a 60 fps share from losing frames to the compositor handing
  over two buffers at once
- **A keyframe request is repeated until it is answered.** The server allows
  each share one keyframe relay a second and relies on viewers asking again,
  but the desktop client asked only once per loss — so a third viewer joining
  within a second of two others, or a request whose keyframe was itself lost,
  waited for the next periodic one. It now asks every second for as long as it
  has nothing clean to show, and the browser viewer asks the moment it starts
  watching
- **Recovery waits for a keyframe that came after the loss.** Frames are now
  judged in the order they arrived, so a keyframe that happened to be queued
  just before a loss no longer resumes the picture over the corruption behind it
- **No frame is dropped quietly any more.** A frame lost where the desktop
  viewer hands frames to its decoder, one Android's hardware decoder had no room
  for, and one the browser sharer dropped before sending (no media key yet, too
  large, or an uplink already full) all used to vanish without anyone noticing,
  and every frame after it was decoded against a picture that was never there.
  All of them now count as loss: the viewer freezes on the last good picture and
  asks for a keyframe, and the browser sharer sends nothing more until it has one
- **Android shows the newest picture, not the one before it.** Its hardware
  decoder finishes a moment after it is handed a frame, and the client looked
  for the result without waiting, so it always found the previous frame's — and
  a still share never showed its last update at all
- **A browser sharer on a slow uplink no longer sends nothing but keyframes.**
  Every frame dropped for a full uplink asked for a keyframe, so under steady
  congestion almost everything that got out was a keyframe, ten times the size
  of a normal frame. Forced keyframes are now spaced a second apart while
  frames are still queued, and a keyframe may use a few slots a normal frame may
  not, so the one that ends a drop always gets out
- **A browser viewer whose decoder cannot keep up stops falling behind.** Frames
  used to queue in front of it without limit and the picture drifted seconds
  behind the voice. Past a few queued frames it now skips to the next keyframe.
  A decoder that fails on every keyframe says so and stops, instead of leaving a
  black viewer
- **Windows: resizing a shared window no longer crops it.** The capture kept
  the size the window had when the share started. It now follows the window, and
  keeps a second buffer so a change that lands mid-copy is not lost

### Changed — the relay no longer banks seconds of video

Every video frame travels on a stream of its own, and QUIC's defaults let a
hundred of them — several seconds of video — pile up inside a slow connection
before anything upstream noticed. The relay then dropped single pieces of
frames, keyframes included, which cost the viewer the whole frame anyway.

- **Fewer frames in flight per connection, sent in order.** The server and the
  desktop client allow 24 frame streams at a time, the server keeps at most
  512 KiB unacknowledged per viewer — about twice what the fastest share needs
  over a 300 ms round trip — and frames go out oldest first. Control messages
  are sent ahead of video, so a full video queue cannot delay them
- **The relay drops whole frames, and asks for the keyframe that ends it.** A
  frame is queued for a viewer only if all of it fits, room is always left for a
  keyframe, and once a frame is dropped the frames that depended on it are not
  sent either. Since that viewer then receives nothing to notice the gap by, the
  relay asks the sharer for the keyframe itself, within the same one-a-second
  allowance a viewer's own request has

### Added — which build am I running

A release version moves once per release and the protocol version moves less
often than that, so between two releases nothing on screen changed when the
client did. In the browser that is worse than merely unhelpful: a page served
from cache is indistinguishable from a freshly built one, and there was no way
to tell whether a reload had picked up the new bundle or quietly re-run the old.

- **The bottom of the settings panel says which build this is** — version, the
  commit it was built from, and when it was built — on every tab, since it is
  the kind of thing you go looking for without knowing which tab to look under.
  A `+` after the commit means the tree had uncommitted edits, and the build
  time is the part that still moves while work is uncommitted. Click it to copy
  the line for a bug report
- **The same line is logged to the browser console at startup**, which is the
  quickest answer to "did that reload actually take?" without leaving devtools
- **The server no longer lets a browser guess how long to keep the page.**
  `index.html` is sent `no-cache` and the hashed files under `assets/` are sent
  `immutable` — previously neither carried any policy at all, which left the
  browser free to apply its own heuristic to the one file whose whole job is to
  name the current bundle. This is the half that makes a reload *work*, rather
  than merely making it observable
- **Release images carry the commit too.** `npm run release` builds in Docker
  from a context without `.git`, so its web bundle and AppImage said `no-git`;
  the commit is now handed in from outside

### Security — a review before the release

Several servers at once raised one question above the rest: can one of them
reach what happens on another? End-to-end encryption held — every connection
has its own keys and sessions, every chat, password and history hand-off is
filed and sent per server, and moving voice closes the microphone and the share
on the server it leaves. One path did not hold, and the review also turned up
older ways to knock a server, or a user, over. None of it had shipped.

- **A server can no longer pull you into voice.** Any server you had open —
  even one you only read — could put you in a voice channel of its choosing on
  its own. The client took that as voice moving there: your call on the other
  server ended, and with voice activation or an always-on microphone, capture
  started straight into a room whose members, and so whose encryption key, that
  server had picked. Voice now only goes where you asked it to: a join, a voice
  channel you created, an invitation you accepted, or a game you allowed to
  place you. Anything else is left at once, and a notice says so. A server that
  already carries your call can still move you between its own rooms, as
  before. The same hole reached honest servers too: when the leave that a
  switch asks for was refused, a later refresh of that room's member list
  pulled voice back
- **A client that never logs in can no longer fill a server's memory.** QUIC
  buffers whatever arrives on a stream, whether the server reads that stream or
  not, and nothing capped the total: a connection could park about 155 MB
  before it had authenticated, 32 connections per address. Everything a peer
  may have in flight is now capped per connection, which also bounds what a
  hostile server can make a client hold for each server it has open
- **IPv6 addresses no longer each count as a separate visitor.** The
  per-address connection limit and the connect-rate limit counted every IPv6
  address on its own, and one subscriber has 2^64 of them to dial from. They
  now count per /64, and an IPv4 client reaching a dual-stack server is still
  counted by its own address. Bans still name exact addresses
- **Pokes can no longer bury the window.** Every poke opened its own popup
  that only a click would close, with a sound and a system notification, so
  anybody on a server could fill your screen at 50 a second. A second poke from
  the same person now replaces their first, and at most five are shown
- **Messages can no longer set off dozens of sounds at once.** On the desktop
  each notification sound opens its own output on the device the call plays
  on; a burst of messages opened one per message. Each sound now plays at most
  once a second, and system notifications come at most every two seconds
- **Joining a channel no longer holds up the other servers.** Joining a voice
  channel or accepting an invitation while sharing your screen waited up to a
  second for the capture to stop, with every other server's commands, and
  push-to-talk, waiting behind it

### Looking ahead

The browser client bridges a short stall with silence, because there is no Opus
decoder inside the mixer worklet to conceal with — real concealment, and the
next packet's forward error correction, wait on a wasm one. On Linux the sharer
now copies every frame the compositor hands over so that the newest is always
there to encode; holding on to the compositor's buffer instead would save that
copy if it ever shows up in a profile.

## [0.9.1] - 2026-09-18

Protocol version 9, unchanged: a 0.9.1 client and a 0.9.0 server still talk to
each other, so a server can be updated whenever it suits. Everything here is the
channel sidebar and the chat pane.

### Fixed

- **One look at a channel you were not in stopped every text channel from
  opening.** Clicking a voice channel, or a text channel you had not joined,
  left a preview up — and a preview outranks the text channel whose chat is
  open, so from then on clicking a channel you *were* in set the state and
  changed nothing on screen. The only way out was clicking the voice channel you
  were standing in, which is the one thing that dropped the preview. Asking for
  a channel's chat now drops the preview along with it, which fixes the same
  wedge in both layouts and on every path into it

### Changed — joining works without a double click

A double click was the only way into a voice channel, and a phone has no double
click: on a touch screen the second tap is eaten as a zoom gesture more often
than not, and nothing on screen ever said what to do instead.

- **The chat pane offers the way in**, the way it already did for text channels:
  click a channel to look at it and a **Join** button sits under its chat, for
  voice channels as well as text ones, password-protected ones included — the
  password prompt opens from the same button. A double click on a voice row
  still joins it, for the hands that have always done it that way
- **A click on a channel opens its chat in both layouts.** The classic sidebar
  previewed a voice channel without bringing the chat forward, so on a phone —
  where the channel list is a tab covering everything else — tapping a voice
  channel looked like it did nothing at all

## [0.9.0] - 2026-09-17

**Protocol 8 → 9.** A client and a server must match exactly, so both have to be
updated together.

### Added — text channels

A voice channel is somewhere you stand, and you can only stand in one place.
That has been true since the first release and it stays true. It was also the
only kind of channel there was, which meant chat lived wherever your voice did:
to read a conversation you had to move your microphone into it.

- **Text channels** are a subscription rather than a move. Join as many as you
  like, read and write in them while sitting in whatever voice channel you are
  in, and leave one from the ✕ on its row. Voice is unchanged: still one channel
  at a time, still the same join, still the same leave
- **A server can put everyone in one on connect.** A channel in `channels.json`
  with `"text": true, "auto_join": true` is joined by every client as it
  arrives — the `#general` a new server wants people to land in. Leave it and it
  stays left: the client remembers that per server and does not re-join on the
  next connection, which is also why the server itself joins nobody. Without
  `auto_join` a text channel is there to be joined by hand
- **Anyone can create one**, from the same + button as a voice channel, now with
  a Voice/Text choice. Like any user-created channel it goes away once the last
  member leaves and the empty-channel timeout passes
- **Joining a voice channel no longer moves the chat pane.** It shows whatever
  you last opened until you ask for something else, which is the modern habit;
  clicking the voice channel you are already in is how you ask for its chat
- Messages are end-to-end encrypted exactly as channel chat already was, one
  sender-key group per channel, and the server still stores no history: a
  newcomer asks the members who offer it, as below

### Added — chat you can keep, and delete, on purpose

Voice and screen share are solved by not persisting: nothing is stored, so
nothing leaks. Text cannot work that way — a conversation nobody can scroll back
through is a worse conversation — but it should not turn the app into an archive
either. So persistence stays opt-in, and the parts of it that were quietly
broken or missing are now finished.

- **You can see who shares.** A member who answers requests for recent chat is
  marked in the member list, so it is visible whether a channel has anyone to
  ask, and who. It is one flag per person, the same shape as mute and deafen,
  and the only thing about chat the server is told — it has always seen the
  requests themselves go past
- **History is merged, not taken from one person.** Different people hold
  different parts of a conversation: whoever was away has the older half,
  whoever just arrived has only the newest. A newcomer now asks up to three
  members who share, and what comes back is folded together in order, without
  duplicates. Each hand-off leaves its own divider, so it is clear which part
  came from whom
- **A message carries an id, inside the encryption.** Minted by its sender and
  never seen by the server, so two people's copies of the same message are
  recognised as one. Chat stored before this release has no id and is still
  deduplicated the old way — same author, same text, close in time
- **Deleting is permanent, and undoable on purpose.** Clearing a channel records
  what was there, and nothing older is ever merged back in. So a channel you
  cleared stays cleared, however many members re-offer it and however often you
  reconnect. If you deleted it by accident, the history button in the chat
  header asks the sharers again and takes the deletion back — a thing you do,
  not a thing that happens to you
- **Chat history is filed per server.** Two servers' `#general` are two rooms,
  and they no longer share one bucket. This closes a hole that `auto_join` would
  otherwise have opened: a server could publish a text channel called `general`,
  have every client join it on connect, and ask for "the history of #general" —
  and be handed what its user had written somewhere else entirely. History from
  before this release is adopted by the first server you connect to
- **A direct message is filed under the person, not their number.** Every
  conversation was kept under the two user ids — and a user id is handed out
  afresh on every connection and passed on as people come and go, so yesterday's
  conversation with one person was shown as today's with whoever holds that pair
  of numbers now, on any server. They are filed by server and name from here on.
  The conversations stored the old way name nobody in particular, so they are
  not carried over; a name is not proof of who somebody is either, which is why
  accounts are the next thing on the list. The list of open conversations in the
  sidebar now belongs to the connection, for the same reason the ids do —
  opening a direct message with somebody brings back what you wrote to them
  before
- **Messages can be given a destruction timer.** Off everywhere unless somebody
  turns it on. A channel's creator or an admin sets one from the gear icon —
  five minutes to seven days — and every message written there from then on is
  deleted by every client when its time is up. A direct message has no channel
  to take that from, so the clock in the chat header is your own: it travels
  with the messages you send, and the other side deletes them when it runs out.
  The timer rides inside the encryption next to the message, where the relay can
  neither read it nor change it, and the moment is worked out from the message's
  own timestamp, so every copy of it goes at once rather than a few minutes
  apart. What a member re-sharing a conversation says about a message is only
  the outer bound: the channel's timer applies to what they hand over as well,
  including to a message they strip it from, and a copy of something already
  here can bring its deletion forward but never push it back. It is a rule about
  the app and not about people — somebody who was there can still keep their own
  copy of what they read
- **How much is kept is yours to set.** The archive keeps a thousand
  conversations — channels and people together, across every server — and the
  oldest beyond that are dropped when chat is next saved. Settings → Data has
  the number, and 0 keeps all of them: what it bounds is how much is written out
  at once, not how far back any one conversation goes, which is five hundred
  messages either way
- **Fixed: the encrypted chat vault could not be reloaded.** It has stored
  messages in a format it could not read back since 0.4.0, so unlocking an
  archive that held any message failed. The format is now v2, and a v1 file is
  read where it still can be — which is every archive that never stored a
  shared-history divider; the others were never loadable by any build

### Fixed — end-to-end encryption

Text channels mean a client holds several channels' keys at once. Everything
below was written for one, and this release is where that assumption is made
good. Two of these are older than text channels and got worse with them.

- **A message is now bound to the channel it was sent in.** The channel id
  inside the ciphertext is checked against the one the server names, rather than
  being taken on trust. Without it a relay could re-label a message from one
  channel as another, and it would be shown, stored, and later shared under the
  wrong channel's name. The same check applies to sender keys, so a member of
  one channel cannot install a key for another. Clients also drop a message for
  a channel they are not in at all
- **Sender keys are rotated when somebody leaves.** The chain key a departing
  member holds used to keep working forever, so a former member of a channel
  could go on reading it. Now the next message sent after anyone leaves starts a
  fresh chain, handed to the members still there. It costs nothing until
  somebody writes, and nothing at all for people who only read. Leaving the
  channel yourself, or re-joining it, forgets the chain rather than cancelling
  the rotation that was due — and a two-person channel, where the one member
  who held your key is the one who left, rotates like any other instead of
  quietly keeping the key they walked out with
- **Media keys are rotated when somebody leaves, too.** Voice, video and screen
  audio share one key per channel, and it used to be minted once and never
  again: a member who left, or was kicked, kept a working key for as long as the
  channel lasted. Now the lowest remaining user id mints the next generation and
  hands it to the others over the sessions it already has — nobody is elected by
  the server, and two members who disagree about the roster for a moment
  converge on the same key rather than going deaf to each other. The previous
  generation stays usable for a moment so the rotation is not an audible gap,
  which is also the only window the member who left can still read
- **A speaker's nonce no longer comes from the server.** Media packets were
  numbered with the session id the server hands out. Two members of a channel
  encrypt under the same key, so a server that gave two of them the same session
  id got the same key and nonce twice — and the XOR of two people talking.
  Each client now picks four random bytes for itself when it joins and carries
  them in the packet header, which is what the README always claimed the nonce
  did
- **A media key is taken only from a member of the channel it is for.** Sender
  keys were checked this way and media keys were not, which is the wrong way
  round: a sender key decides what one person can read, a media key is the key
  the microphone encrypts under. Anyone able to open a pairwise session with a
  client — which is anyone on the server — could hand it a key for the room it
  was standing in, and a relay willing to carry that could then listen to
  everything said in there. The key is now refused before it is opened unless
  the roster puts its sender in the channel, and it is refused again if the
  channel named inside it is not the room we are in — believing that would
  otherwise take away sending, receiving and passing the key on, all at once,
  with nothing on screen to say why
- **Key generations wrap instead of running out.** They are numbered with two
  bytes, and the last number was treated as the last generation there could be:
  a member on their way out could send it and every rotation after that would
  be refused, freezing the channel on the key they were walking away with —
  which is the one case rotation exists for
- **A shared history is accepted only from a member of that channel**, like the
  keys. It arrives over a pairwise session, so it never needed the channel's
  group key; a stranger with a colluding relay could hand a client a
  conversation of their invention, which it would file, show and pass on
- **Leaving a voice channel no longer resets the pairwise session with the
  person who left.** It made sense when the only place you shared with somebody
  was the channel you stood in. Now they may be in three text channels with
  you, and dropping the session meant the next thing they did anywhere started
  a second key agreement with them — two sessions for one person, which shows
  up as one message that cannot be read and then one that quietly decrypts
  "with the previous session state" — while their sender key was not handed
  over next door because we believed there was no session to hand it over
- **A text channel cannot be anonymous.** Pseudonyms hide a member who is
  nowhere else, and a text channel is one you are in *besides* the voice channel
  you stand in — where the same user id carries your real name. The server
  refuses the combination at creation, in `channels.json` and at runtime rather
  than offering privacy it cannot deliver. Anonymous voice channels are
  unchanged
- **A text channel's member list no longer names the voice room its members are
  standing in.** Each roster now describes the channel it is a roster of
- **A member who was already in a text channel could not be read at all.** Their
  messages, and the channel's history, arrived as "decryption failed" until one
  side left and re-joined. Three things caused it together, and each is fixed
  where it was: a client recorded having handed its sender key to peers the
  server had dropped it for — it hands one to every peer it opens a session
  with, wherever they are, and the server relays only between two members — so
  it then skipped the person who had actually never received it; nobody was
  responsible for handing a key *to* a newcomer, because a text channel does not
  move anybody and the member therefore learns of the join from a broadcast
  alone; and leaving a voice channel forgot the keys of every channel the two
  shared, so simply changing rooms broke the text channels next door. A sender
  key now goes to a member of the named channel and nowhere else, members hand
  theirs over the moment somebody joins, and a leave only forgets the channel it
  was a leave from
- **A message that could not be decrypted is no longer passed on as history.**
  The placeholder was stored like any other message and handed to the next person
  to join, which spread one member's missing key down the whole chain of people
  who arrived after them. It now stays on screen for whoever could not read it,
  and is offered to nobody; incoming history is filtered the same way, because
  the peer on the other end may be running an older client
- **Asking for a channel's history again works when it is most needed.** The
  button required the other member's group key, which is not what a history
  hand-off travels over — so the one repair available after a key went missing
  was refused for the very reason it was being used. It now needs only the
  pairwise session it actually uses

### Security — a review before the release

Text channels and the second layout went through a full audit of the crypto,
the server and the seam between text and voice. What it found is below. None of
it had shipped.

**End-to-end encryption**

- **Shared history is bound to its channel, like everything else.** A hand-off
  named its channel only on the envelope the server writes, so a relay could
  take Alice's history of a private channel, label it as a public one Bob is in,
  and watch Bob merge it, file it, and offer it onward. The channel now travels
  inside the ciphertext and is checked against what the server claims
- **A client answers only members of channels it is in.** A request for history
  was answered on the strength of the user's own opt-in alone; a sender key was
  installed from anybody at all. Both now require that the channel is one we are
  in and that the other person is in it with us. It does not make an untrusted
  server harmless — it can still place somebody in a channel — but it has to do
  it where the member list shows them, instead of silently
- **Shared history is shown as second-hand.** There is nothing to check an
  archived message against: identities are per-connection and never written
  down, so nothing signs one. A member could therefore hand a newcomer an
  invented conversation attributed to somebody else, and it would be
  indistinguishable from what that person actually wrote. Merged history is now
  marked as what it is and stays marked when it is passed on, so a conversation
  still outlives its last original witness without a fabrication ever passing
  for first-hand
- **A message id cannot be squatted, or used as storage.** Two members'
  copies of a message are recognised by the id its sender minted — but the
  comparison ignored who sent it, so one member could shadow another's message
  by reusing their id. The sender is part of the comparison now, and an id
  arriving from the wire is bounded, rather than going into the encrypted
  archive at whatever length it was sent at
- **A message for a channel you just left no longer lands in that channel's
  archive.** Leaving while somebody was mid-sentence wrote
  "[encrypted message — decryption failed]" into the history of the channel you
  had left, with an unread badge and a sound. The check that drops such a
  message had been folded into the same step as the decryption, so failing it
  looked like a failure to decrypt
- **A far-future timestamp cannot silently disable history.** One message
  claiming the year 8000 — or an honest client with a dead clock battery —
  followed by clearing that channel set the "deleted up to here" mark past every
  future message, and nothing merged into that channel again. Timestamps are
  now bounded where they enter
- **The browser client and the desktop client share the code that was drifting.**
  The membership rules, the sender-key lifecycle, the message envelope and the
  history payload were written twice, once in Rust and once in TypeScript. Three
  of the faults above were that hand-port disagreeing with itself — including a
  rotation the desktop client performed and the browser skipped. There is one
  implementation now, in the WASM bridge the browser was already using

**The server**

- **One message can no longer disconnect a whole channel.** The relay re-wraps
  a client's ciphertext with a sender and a timestamp, which could push the
  result past the frame size every client refuses — so a single large message
  dropped the connection of everyone in the channel. Blobs are bounded on the
  way in, and the encoder refuses to emit a frame nobody could read
- **Text channels cost a budget.** A subscription is not a move, so joining and
  leaving one is not self-limiting the way changing rooms was: flapping it
  announced the change to every connected session each time. Subscribe/leave,
  the history-sharing flag, mute, deafen, the audio filter and channel options
  now each draw on a per-session budget
- **A connection can no longer hold every channel open.** Channels a user
  creates used to free themselves when their creator moved on; with
  subscriptions the creator can stay in all of them, and fifty of them is the
  server's limit for everybody. Creation is bounded per user, and the join rate
  bounds the trick of re-entering a channel to keep its deletion timer from
  firing
- **Malformed frames cost what valid ones cost.** A packet that framed but did
  not decode spent no rate-limit budget and wrote a log line, which made the log
  the cheapest thing on the server to fill. The budget is charged per frame now,
  and neither of those lines is written at info level
- **A request for somebody's chat history honours their answer.** The server
  broadcast the "I share history" flag and then never read it; a member who had
  turned sharing off was still asked, and repeatedly, by as many people as cared
  to. The flag is enforced, and the budget for answering belongs to the person
  answering
- **A fan-out no longer holds the lock every voice packet needs.** Broadcasting
  to a channel held the global channel lock across the whole send, and the lock
  prefers writers — so one person toggling mute could stall the media relay.
  Recipients are collected under the lock and sent to after it is released, as
  the media path already did
- **A channel that hides its members hides them on the way in and out too.**
  Joins and leaves are announced to everybody, because the same message doubles
  as the member count — and they carried the user id even where the name was
  blanked. With a `#general` everybody is in, every id has a name against it,
  so those ids alone rebuilt the member list a hidden or password-protected
  channel exists to withhold. An outsider is now told the count changed and
  nothing else
- **Both ends know the message budget.** The server charges a token per message
  and drops what cannot pay, quietly — and a client that means no harm can go
  over it just by arriving on a busy server, where it asks for a key bundle per
  person and then hands a key to each of them per channel. What it lost there
  was the worst thing to lose: a key that never arrives is a member who cannot
  read the channel, with nothing to say so. The rate is one number both sides
  are built from now, and each client keeps itself under it. The budget for
  relaying a key is also per recipient rather than per sender, because the cost
  falls on the recipient: handing a key to forty people is what honest software
  does, and sending forty at one person is not
- **Changing a channel's password or proximity mode costs what changing its
  other options costs**, and announces nothing when the value did not change;
  joining a channel is budgeted like leaving one; starting and stopping a
  screen share, both of which tell a whole channel, are budgeted at all
- **A game's audio filter keeps up with the game.** In a routed channel the
  client tells the relay who the player can hear, and that shares nothing and
  announces nothing — but it was drawing on the budget meant for the flags the
  server does announce, which allows two a second where the SDK documents
  twenty. The surplus was dropped without a word, so the relay went on culling
  by a filter the game had moved on from: somebody standing next to you that
  you cannot hear, with nothing on either screen to say why
- Smaller: a per-IP connect rate, pre-keys bounded at authentication as well as
  at upload, an abandoned channel-deletion timer that slept instead of being
  cancelled, ids that are refused rather than allowed to overwrite a live
  session or replace General, declining an invitation that was never sent no
  longer reaches the channel's creator, a duplicate login is no longer a log
  line anybody can ask for at will, and the widest broadcast on the server is
  built once rather than once per recipient

**A second pass over the same ground**, after the first one's fixes had been
written. Everything below came out of reading them again.

**Nothing limits how many conversations you can follow.**

- **The cap on text channels is gone.** A build between 0.8.0 and this one let a
  client hold sixteen at once. It was there to stop one connection creating
  channels and subscribing to every one, so that none of them ever emptied and
  expired — and it did that by charging the user for it, on a server whose owner
  had decided how many conversations it runs. The hoarding is answered where it
  happens instead: a channel starts its own deletion timer the moment it is
  created, so one nobody joins goes away by itself. Which was also a hole of its
  own — a channel whose creation succeeded and whose join was refused had no
  members and no timer, and stayed in the map for the life of the server. Enough
  of those and nobody could create a channel again
- **The budgets are sized from the server, not from a number.** Joining a
  channel, handing each one's members a key, asking each one's members for its
  history: every one of those has a per-session budget, and each is now derived
  from how many channels this server can hold. A client that connects and
  subscribes to all of them can pay for doing it once, whether that is five
  channels or five hundred
- **A server can be as large as its config says.** The ceiling on concurrent
  connections was a constant of 256, and ten per address, whatever `max_users`
  said — so a server told to take more users simply could not, with nothing in
  the log to say why. Both follow the configuration now: connections are
  `max_users` doubled, because a browser client holds two of them, and
  `max_connections_per_ip` (32 by default, so sixteen browser users behind one
  household or office address) is a setting rather than a constant
- **A reconnect no longer asks for the same channel twice.** Rejoining what you
  had open and joining what the server auto-joins are two paths to the same
  channel, and both ran; each one costs a join from the same budget, so a
  reconnect to a server with a handful of auto-joined channels could exhaust it
  and land you outside channels you had been in, with a wall of "slow down"
  where the chat should be

**Keys**

- **A channel can no longer end up with no media key at all.** The key is minted
  by the lowest-numbered member and re-minted by whoever is lowest after a
  leave — but re-minting was refused when we held no key to succeed, which is
  exactly the position the last remaining member is in when the one who held it
  disconnects. The channel then had no key, everyone who joined later elected
  the same member, who was still waiting, and nobody in that room could speak
  for as long as it existed. Holding no key is now the reason to mint the first
  one rather than the reason not to
- **A message written before the channel had a key is sent under the current
  one.** Messages typed before any member holds your sender key are kept and
  sent when one does. If somebody left in the meantime the chain they hold is
  the one those messages went out on — the rotation only ever ran for a message
  typed after it. It runs for these too now
- **A pre-key bundle is checked for size.** The key material a client uploads is
  opaque to the server and kept until they disconnect. Nothing bounded how long
  each piece was, so one client could park a hundred blobs of any size in the
  server's memory — and a bundle built from them was a message too long to send
  at all, which the requester was never told: they simply could never open an
  encrypted session with that person again
- **Everybody's budget for relaying keys to somebody forgets them when they
  go.** One rate limiter per person you have shared a channel with, and user ids
  are never handed out twice, so on a busy server a long-lived session
  accumulated one for every person who had ever passed through

**Smaller, all of them things that only show up under load or over a long
uptime:** the sweep that bounds the connect-rate table runs on a timer instead
of on every connect once the table is large, because it walks the whole table
and a flood of addresses otherwise makes every connection on the server pay for
it; a channel description in `channels.json` is bounded like a channel name,
since the channel list is one message and one over 64 KiB cannot be sent, which
would leave every client seeing a server with no channels at all; a message the
server builds and cannot frame says so in the log rather than vanishing; the
desktop client's outgoing control queue is no longer fixed at 1024 messages,
which a connect to a busy server could fill — the task that filled it is the one
reading the socket, so it stopped reading, and the server dropped the keys
arriving for it; and the list of text channels you have left keeps the newest
entries rather than the oldest, so leaving a channel on a well-used server is
not quietly undone at the next connect.

**Fixed: a channel two people joined in the same instant had no media key at
all.** One member of a channel mints the key and hands it to everyone else, and
the member who did it was "whoever is alone here" — but two clients arriving
together each see the other in their very first roster, so neither was alone,
neither minted, and nobody in that channel could speak until somebody left and
came back. It is now the same election that decides who re-keys after a leave:
the lowest user id in the roster. Ids only ever increase, so that is the
longest-present member and a newcomer never mints over a key that already
exists.


### Looking ahead

Accounts and server-stored history — so a conversation carries on while you are
offline — are the next step, and this release is shaped to leave room for them:
message ids live inside the encryption and are stable across every copy, the
merge and the deletion watermark work against any source, and chat is already
filed per server. Two things are deliberately not solved yet. Signal state is
ephemeral per connection by design, so ciphertext a server kept would be
unreadable after a reconnect: server-side history needs a long-lived per-channel
key shared between members. And accounts need a persisted identity with a way to
show when it changes. Neither is in this release.

### Added — a second layout, and it is the new default

VoIPC has always looked like TeamSpeak: channels on the left, members on the
right, voice and status bars along the bottom. That is a good layout and it is
not going anywhere — it is **Classic**, and it is one click away. It is also not
the shape most people arriving here have spent years in, so there is a second
one, **Modern**, inspired by the chat apps they come from. (A build between
0.8.0 and this one called it after the app it is shaped like. It has a name of
its own now, and a layout or palette chosen there is carried over, not reset.)

- **A modern layout**, beside the existing one and switchable at any
  time from Settings → Appearance. Server rail down the far left, channel
  sidebar with the people in **every** channel nested under it, chat in the
  middle, members on the right, and your own name with the mute and deafen
  buttons in the bottom-left corner. A click previews a channel and a double
  click joins it, the same as the classic layout — the two sidebars look nothing
  alike and behave identically, because they call the same functions
- **You can see who is where without going there.** The names for a channel you
  are not in are never pushed to this client — a join is broadcast to everyone,
  because it doubles as the user-count update, but it carries an empty username
  to anyone outside the channel it names, so that moving between an anonymous
  channel and an ordinary one cannot hand outsiders both names for the same
  person. So the sidebar asks, through the query the server already answers
  carefully: a channel that hides its members or carries a password tells nobody
  outside it who is in there, an anonymous one answers with its pseudonyms, and
  an admin is answered where everyone else is refused. Every one of those rules
  stayed on the server, which is where it was; the client only decides when to
  ask, and coalesces so a filling channel is one question rather than ten
- **Modern is the default**, and you are asked once, on the first connection,
  while you are still in the lobby where voice is off — after the audio setup,
  because a microphone nobody can hear is what ruins a call and a layout is not.
  A layout you picked is kept. If you never picked one there is nothing stored to
  keep, so you get the default and the question, and Classic is one click away in
  Settings → Appearance or from the server-name menu. Skipping is not an answer,
  so the offer stands next time
- **The virtual room, the mixing desk and a screen share open full screen** in
  the modern layout, the way an activity pane does, and close with Escape. The
  classic layout keeps them in the centre column. Both read the same selector,
  so the room button in one and the room button in the other are the same button
- **On a phone it is the phone shape you already know**: rail and channels swipe
  in from the left, members from the right, chat in the middle. Horizontal drags are the
  drawer's and vertical ones stay with the scroller, so the message list still
  scrolls at full speed; the mixer's faders and the room's avatars say they do
  their own dragging and are left alone. There are buttons for all of it too — a
  drawer you can only reach by swiping is a drawer some people cannot reach
- **The sidebars can be dragged**, in either layout, and each layout remembers
  its own widths. Double-click a divider to put it back. The member list folds
  away and stays folded

### Added — it does not have to be dark blue

- **Four palettes**: Slate dark, **Slate light** — the first light theme this
  app has had — VoIPC dark, and AMOLED black, which is genuinely black
  rather than very dark grey, for a phone where that is a pixel that is off
- **A new install follows the system.** Slate dark is the default, and on a
  machine set to a light theme the app opens in Slate light instead — browsers
  report it through `prefers-color-scheme`, Android and Windows pass it to the
  WebView. Consulted only when nothing is stored: a palette somebody chose is
  theirs, and sunset does not get to repaint it
- **Every colour can be changed**, one by one, and previews as you drag the
  picker. It is not a skinning engine; it is the seventeen custom properties the
  whole UI was already drawn from, with a colour input each
- **Compact messages** and a chat text size, and an interface zoom from 80% to
  150%
- **A palette cannot ship unreadable.** The unit tests hold every shipped
  palette to WCAG AA on the pairs that actually occur — text on each surface,
  the accent on a sidebar — and the browser test measures the contrast of a real
  channel name against the real sidebar behind it, in the light theme, in the
  live document. That is how the blurple in the Slate palettes ended up lighter
  than the one it was taken from: `#5865f2` is a fill colour with white on top,
  and as text on those greys it measures 2.99:1, which is why the apps that use
  it put blue links

### Changed

- **A server's `auto_join` text channels are actually joined now.** The join was
  fired from the channel list, which the server sends as part of logging in —
  while the client is still finishing its own connect, so the command was
  refused with "Not connected" and the `#general` a server wants everyone to
  land in stayed empty. It now waits for the connection, and the browser test
  covers it with a `channels.json` of its own
- **The modern layout fits a phone.** Found by testing on one, over a real
  server: it drew under the status bar and under the navigation bar, so the
  header collided with the clock and the user panel — with the settings gear on
  it — sat under the system buttons, where a tap opened the recents screen
  instead. The shell now keeps out of both insets. The push-to-talk bar, which
  is fixed to the bottom and makes room for itself nowhere, covered the message
  input and half the voice panel: the space it needs is measured from the bar
  itself now, in portrait and landscape. The member drawer opened a 130-pixel
  sliver rather than the full width. The Settings dialog was drawn under the
  push-to-talk bar, so its last rows could not be reached
- **Android's system bars belong to the app now.** `enableEdgeToEdge()` was
  called with no arguments, which reads the *phone's* day/night setting once at
  startup and paints a 90%-white scrim across the navigation bar — a cream slab
  under a dark app — and picks the icon colour to match the system rather than
  the app. Both bars are transparent with no scrim, and the status and
  navigation icons now follow the palette: dark icons on Slate light, where they
  used to be white on white and simply missing
- **Android stopped writing the call, and its keys, into logcat.** The logcat
  layer was registered with no filter at all. Two things came out of that. The
  volume: the JNI wrapper's three lines per call and quinn's per-packet tracing
  measured, on a phone idling in a voice channel, about 20,000 lines and 6.7 MB
  **per second** — 66 MB in the ten seconds it took to measure, now 0. And the
  contents: at `info` the Signal implementation writes base keys, prekey ids and
  sender-key distribution ids, and logcat outlives the session and lands in any
  bug report. In an app whose whole argument is that the keys stay with the
  people talking, that was the wrong place for them. The default is now our own
  crates at `info` and everything else at `warn`, so third-party problems still
  surface and third-party bookkeeping does not. `RUST_LOG` still overrides it
- **The leave ✕ and the channel settings gear appear without a hover**, which a
  touch screen does not have. On a phone the only way to reach either was to
  press and hold a channel row, and letting go joined the channel instead
- **Settings is in the server-name menu** in the modern layout, beside the
  layout switch — a second way in that does not depend on the bottom of a drawer
- **Picking a channel on a phone shows the chat**, in the modern layout too. The
  channel list is a drawer over the chat there, so a tap that only changed what
  was behind it read as a tap that did nothing. Both layouts answer the same
  request now
- **Neither layout is painted before the settings are read.** The window used to
  show the default shell for the length of one config round trip and then swap —
  invisible while the default was the one most people had, and not once it was
  the other one
- **The layout is now a component, and App.svelte is the event bus.** The two
  shells are siblings; everything under them — the channel dialogs, the member
  menu, the admin dialogs, the create form — moved into shared modules mounted
  once, so there is one copy of each however many layouts exist. ChannelList went
  from 861 lines to 386, UserList from 820 to 258, VoiceControls from 607 to 369,
  StatusBar from 368 to 150
- **Push-to-talk, Ctrl+M, Ctrl+D and the tray's toggles live outside both
  layouts now.** A layout is a subtree that is destroyed and rebuilt when you
  switch it, and doing that to the key handlers mid-call would either lose
  push-to-talk or leave two copies racing each other
- **Appearance settings are one stored object**, opaque to the backend and owned
  entirely by the frontend. It is the only setting written that way, and the
  reason it may be is that nothing on the other side reads it — so a new palette
  colour is a change in one language rather than five. Settings written by a
  newer build survive an older one saving over them

### Fixed

- **Muting yourself from the mixing desk did not mute you in the member list.**
  The desk set the flag directly instead of going through the helper that also
  patches your own row — which exists because the server deliberately does not
  echo your own mute back to you. So the desk said muted, the member list said
  not, and only a channel change made them agree
- **Android's volume-key push-to-talk opened the microphone without the app
  knowing.** It called the command directly and never set the transmitting flag,
  so the voice bar showed nothing and voice activation could not tell the
  microphone was already open
- **The phone's push-to-talk button worked in the lobby**, where voice is off:
  holding it started a capture task with nowhere to send
- **A mobile unread badge always fell back to a hard-coded red**, because it
  named a colour variable that has never been defined. Four more colours carried
  fallbacks that disagreed with the real value — dead today, and a trap for
  whoever renamed one
- **The channel settings dialog's checkboxes are addressed by name now.** The UI
  test clicked them by position in the list, so adding an option — or moving the
  dialog into its own file, which is what happened — would have quietly set the
  wrong ones and failed somewhere else entirely

## [0.8.0] - 2026-09-11

Protocol version 8 — client and server must be updated together. A channel can now ask the server to forward each voice only to the people who should hear it, which is a new channel option and a new client message; everything else here is client-side and would have shipped without a bump.

### Added — a mixing desk

Everything the game SDK could ask for was reachable by exactly one thing: a game. Now it is yours too, in any channel no game is driving.

- **A mixer takes the centre column**, the way the virtual room already does, with a tab of its own on a phone. One channel strip per lane, yours pinned at the front: a level meter beside a real vertical fader, a mute, an effect, and the three scalable effects under a disclosure. The faders are 44 px wide and at least 120 px long, so they can be used with a thumb
- **A lane is a lane.** Your microphone on the way out and each person's voice on the way in are the same thing pointed in different directions, so they carry the same four controls and nothing else: an **effect** (a preset), and **muffle**, **reverb** and **water** at 0–10 each. Reverb and water are scalable effects sitting beside muffle, not a room, not a bus and not a special case. The desk renders every strip from one template, and both the Rust mixer and the browser worklet assert that the two directions produce the same samples from the same settings
- **Thirteen effect chains instead of two.** Five radio grades (`radio`, `cb`, `walkie`, `aviation`, `police`), five phone grades (`phone`, `landline`, `mobile`, `badvoip`, `intercom`), plus `megaphone`, `gramophone` and `robot`. They are one parametric chain — band, drive, hiss, crackle, bit-crush, ring modulation, squelch — driven by a table, so a CB really does not sound like an aviation set, and a new voice is a row rather than a branch. Every id is a valid game-SDK `mode` and appears in `capabilities`
- **Per-source level meters**, so you can see who is loud before you reach for a fader
- **Radio, phone, the squelch and the room now render in the browser too.** One copy of the chain serves the worklet, the sender path and the tests, and both languages assert the same thirteen pinned levels, so the desktop mixer and the browser cannot drift apart unnoticed
- **A voice changer for your own microphone**, meaning all four controls and not just the effect. Everyone hears them: they are rendered into your voice before it is encoded, so no listener can switch them off, and they stay yours even while a game drives the channel. The microphone test plays the whole lane back to you
- **The only asymmetry left is who a setting reaches**, and it is not a control. Your own lane goes out to everybody; an incoming lane only changes what you hear, and a game takes the incoming ones over while it drives — the same speaker can be heard directly by one listener and over a phone by another, and only the game knows which. Faders and mutes stay yours throughout

### Added — routed channels, and what the server is told

A proximity channel a game drives can be a whole map. Every listener receiving and decoding every talker is the thing that stops it being one, so a channel may now ask the server to forward selectively. It is **off everywhere by default**, because it is the only state in which this server is told anything about who hears whom — and where it is on, the people in it are told, in the same words in the README and in the toast they get on the way in.

- **`routed`, a channel option** beside hidden, anonymous and hide-members, in `channels.json` and in the channel dialog, with a paragraph under the checkbox saying exactly what it shares. The channel list marks such a channel **R**
- **Two writers, one rule.** A client says which members it wants to hear (`SetAudioFilter`), which is what a game mod already worked out to cull the mix. A game server may also `POST /game/v1/routes` with a bearer token from `game_token`, and that one is authoritative — so a patched client asking for everybody gains nothing
- **Buses are opaque.** The game server hashes and salts its own names per run before sending them; the relay hashes them again, resolves "who may hear whom" on receipt, and forgets them. No coordinates, no ranges, no radio channel names, no job names — and the endpoint refuses a body with any field it does not know, so a coordinate cannot arrive by accident. There is deliberately no way to read anything back: a game token is not an admin token, and a `GET /sessions` would walk straight past an anonymous channel's pseudonyms
- **Fails closed per session, open per table.** Somebody a live table does not list hears nobody; but a table that expires, or was never posted, hands the whole channel back. The other way round, "stop the game server from posting" would be the whole attack
- **It is not cryptographic separation, and the README says so.** The channel still shares one media key: this stops packets reaching a cheat client, not a cheat client from reading the ones it does get. That is still strictly more than SaltyChat, YACA, TokoVOIP, TFAR or ACRE2 enforce, which is nothing
- **The endpoint is bounded by the roster.** Resolving buses intersects every listener with every speaker, so a body naming more players than the server can ever hold is refused rather than turned into a table of that size squared. An empty `game_token` is treated as no token — otherwise a placeholder in a settings file would have made a request carrying no credentials at all compare equal and pass. A table that has expired no longer gets a vote on whether the next `epoch` is new enough, so a game server that restarts without changing `boot` is not refused for ever, and a run of refusals is logged once rather than a few times a second
- **A client's "these are the ones I want to hear" goes when the channel does** — when they leave it, and when its `routed` flag is switched off — so switching routing back on cannot enforce an answer from another day against people who are not the same people any more

### Added — VoIPC asks about your audio once, instead of finding out mid-call

A voice app whose first call is "I can't hear you" has failed at the only thing it does. Everything needed to avoid that was already in Settings; what was missing was anybody being walked through it.

- **A four-step setup on the first connection**, while you are still in the lobby where voice is off anyway: which microphone (with a meter that says *we heard you*, or that you are clipping), which ears are which (a voice plays hard left, then hard right, and the screen names the side — so headphones on backwards is something you find out now rather than in a call), and how your microphone opens. On the web it asks for the microphone first, and a refusal is finally said out loud instead of becoming blank device names
- **Every answer is saved as it is given**, through the same per-setting command Settings uses. Quit halfway and you keep what you chose. **Skip is on every step**, and skipping leaves the offer standing rather than marking it done
- **The same screen is the re-pick** when a device you chose is unplugged: it opens on that one step and nothing else
- *Run audio setup again* in Settings, for when something changes
- **Push-to-talk key capture is one implementation now** (`lib/keybind.ts`), shared by Settings and the setup, with a test — including the case only push-to-talk has, where a bare Ctrl is the binding. It also warns when the key you picked is Ctrl+M or Ctrl+D, which also toggle mute and deafen
- **`start_output_test`**, which had no equivalent: the spatial test needs a connection and takes eight seconds to answer a question this answers in two

### Added — the rest of the games

- **[docs/GAMES.md](docs/GAMES.md)**: a row per game — how a mod reaches VoIPC there, whether it can see the other players or only its own, and what that costs. Three tiers: nine engines that can do everything (FiveM, RedM, alt:V, RAGE:MP, MTA:SA, Garry's Mod, Minecraft with a client mod, Unity, Unreal), three that can only see their own player and want beacon mode, and five where no client-side code is possible at all — which is the argument for a routed channel driven by the game server. Plus World of Warcraft, and why it is deliberately not shipped
- **MumbleLink**: some games write their own player's position into shared memory rather than letting a mod talk to anything. It takes the same "a game is driving" slot a mod's `hello` takes, so the two cannot write the listener's position at each other, and whichever arrives second is refused rather than fighting. Guild Wars 2 is the case worth having — ArenaNet writes it natively and documents it, so proximity voice there needs no addon and no grey area. VoIPC reads **the first 44 bytes and nothing else**: the fields after them name the player's game account and which server they are on, and what is not read cannot leak. A stale block (a game that closed without clearing it) stops the feed rather than freezing a position on the wire. Off by default, and it still only reaches other people if beacon broadcasting is allowed
- **Two compatibility shims.** `sdk/fivem-voipc-pma/` and `sdk/fivem-voipc-salty/` answer the export names pma-voice and SaltyChat answer. ESX, QBCore, Qbox and the ox resources are not voice integrations of their own — they call one of those two — so switching is: start the shim, stop the old resource, touch no framework script. Where the models genuinely differ (SaltyChat's secondary radio, per-resource volume, mic clicks, radio towers) the shim says once what it is not doing rather than failing quietly, and the natives no shim can stand in for come with the grep that finds them
- **Calls are groups, not pairs**, in the FiveM resource: a conference call is the same thing with three people in it, and both shims hand their callers a channel id rather than a partner. pma-voice lets a *client* name its own call channel and a call id is guessable, so that one path goes through a new `Config.canJoinCall` hook — default open, as pma-voice is, and documented as the thing to close
- **MTA:SA's origin** (`http://mta`, a bare host with no path — RFC 6454) is allowed out of the box, with a test that `http://mta.attacker.example` still is not

### Added — the game SDK grows a radio and a phone

A proximity plugin has always made you choose: somebody is *either* on your radio *or* standing next to you. VoIPC no longer asks.

- **Layers: one speaker, heard up to four ways at once.** A player entry may carry up to three `layers`, each a full spec of its own — position, range, volume, muffle, effect chain, **which ear**, and **how late it arrives** — all rendered from the one Opus stream. So a colleague two metres away who keys their radio is heard twice, as themselves and over the air; and the tinny earpiece of somebody's phone leaks *at their own head*, two metres from you, which is a thing no TeamSpeak plugin can express
- **`pan`**, −1 to 1, puts a render in one ear with no softening clamp: "the phone is at my left ear" is not an estimate, unlike a world direction. **`delay`**, up to 100 ms in 20 ms steps, is the radio arriving a beat after the voice in the room
- **`mode: "off"`** leaves a speaker out of the mix but keeps their layers, which is how a call partner on the other side of the map is heard at all
- **`{"type":"transmit","on":true}`** holds the player's push-to-talk while their in-game radio key is down, so they hold one key instead of two. Off until they allow it in Settings, it can never talk over mute, and it is let go when the socket closes, when another game takes the mix, when they leave the channel, or after 60 seconds — sending it again while the key is still down keeps a long transmission going, which is what the shipped resource does when it sees the 60 second release
- **Beacon mode** (`hello.mode: "beacon"`) is for games whose mods can see where *their* player is and nothing more: VoIPC broadcasts that one position to the channel, encrypted with the channel key like voice, and the other members place themselves. Off until the player allows it, and it sends at a constant rate so the relay cannot read "moving" and "away from the keyboard" out of the packet timing
- **`modes` beside `capabilities`** in the `state` reply: what `mode` accepts, without the feature flags mixed in, so a mod's dropdown lists chains rather than "layers, pan, beacon"
- **The FiveM resource does radio and phone for real**, and is the reference for layers. Membership, keying and the **job gate** live on the game server, because a FiveM state bag only reaches clients that have that player in scope — and the other end of a radio never is. `Config.canJoinRadio` and `addChannelCheck` are where a framework's job check goes; the VoIPC server is not told that radio channels exist

### Security — the game SDK, audited and tightened

Every one of these was reachable before this release. A mod is trusted to place people in the channel it named, and nothing else.

- **A refusal no longer names you.** `hello` with the wrong `server` answered with the player's user id, username and mute state — so any page on an allowed origin (every `cfx-nui-*` resource on every FiveM server, any `localhost` page, any local process) could learn who was at the keyboard, and find their server by guessing until the answer changed. It now carries the version and nothing else
- **Speaking and mute pushes stop at the channel the game joined.** They were keyed to a user id that was set once and never cleared, so a mod went on receiving who-talks-when after the player walked into a private channel, until its socket died. They are also now limited to the players the mod listed: the socket is not a directory of who is in the room
- **One origin owns the mix.** Ownership went to the newest `hello`, and every `cfx-nui-*` origin is trusted, so any other script on the same game server could take placement off the voice resource — and two of them fighting is silence, because each takeover clears every placement. A different origin is now refused while the owner's socket lives; the same origin still takes over, which is a resource restarting
- **`hello` must name a channel.** Without one a mod armed itself on whatever channel the player was in — including a private, non-positional one, where no banner says a game is driving and yet every voice can still be given an effect
- **The channel a game drives is protected properly.** `hidden` keeps it out of the channel list, which is discovery and not a lock: a player who knows the name could join it with no mod running and hear every talker at full volume, undistanced. The shipped `channels.example.json` now gives that channel a **password** as well, and the FiveM resource keeps it in a `server_script` — `config.lua` is downloaded to every player, so a password in it is a password everybody has. The server hands it to a client at the moment it joins, through a new `mayUseVoice` hook, at most once every five seconds per player. With `routed` on, a game server's table still silences anyone it does not list, in both directions
- **A player may be listed once.** On a server where players publish their own VoIPC id, a second entry for somebody else's id took over their voice: last write won, so they were heard at the claimer's position or culled out of everyone's mix. Refused now, on both sides — the shipped FiveM resource also ignores a claim on an id somebody else holds
- **The socket is rate-limited.** Nothing bounded `update` frames, each of which takes the lock the mixer needs every 20 ms; and a `hello` loop with a wrong password raised a toast per attempt. Updates are acted on at up to 50 a second, `hello` at one
- **A game's name cannot paint the UI.** `game` and `resource` went into a toast and a banner unfiltered; they are now capped at 32 characters with control characters, zero-width marks and both kinds of bidi override stripped
- **Taking consent back stops what is happening, not what happens next.** Both switches were read when the game next asked, so unticking *let a game press my push-to-talk* left the microphone open for up to a minute, and unticking *let a game broadcast my position* went on broadcasting until the mod's socket died. They now act at once — and switching the integration off, which is the escape hatch, lets go of a held microphone instead of leaving it open for the rest of the session
- **A game's release of the push-to-talk no longer makes the app forget your own key.** It raised the same event a global hotkey does, so the window stopped believing you were transmitting; your key release then closed nothing, and the microphone stayed open — reachable by any mod merely connecting, whatever it was allowed to do. It also could not be made to churn the capture device: a press too soon after the last one is dropped, and a socket that has been replaced by a newer one can no longer release the microphone the new one is holding. A *release* is never dropped, though. Rate-limiting that edge as well would have been the same bug from the other side: a game's key handling runs once per frame, so a tapped radio key is a press and a release about 16 ms apart, and dropping the release left the microphone open until the 60 second cap out of one tap
- **One origin may hold two sockets, not all of them.** Every `cfx-nui-*` page is a trusted origin and a socket that pings never times out, so a third-party script could hold every slot and the voice resource's next restart would be answered `503` for the rest of the session. Eight sockets in total, two per origin, and a `hello` loop against the rate limit now closes the socket instead of being answered for ever
- **`set_position_sync` is refused while a game drives.** Only the checkbox was disabled, not the command underneath it — and taking that path would have cleared the game's placements and started broadcasting a position the *game* chose
- **A peer's position beacon is checked before it is decrypted**, so a flood of them costs no AES-GCM while we are ignoring them anyway

### Added — a mod you can run instead of a game

- **[`sdk/test-mod.mjs`](sdk/test-mod.mjs)**, a fake mod in one dependency-free file. It drives the whole pipeline against a running client — `hello` joining the named channel, an update placing two players with a radio and a phone layer, a duplicate id refused, `transmit` opening and closing the microphone, a second origin refused the mix — and prints a line per rule in [docs/SDK.md](docs/SDK.md). `sdk/test-page.html` is the one with sliders; this is the one that answers "is it me or is it VoIPC" in ten seconds

### Added — you can see what the game is doing

- **A toast when a game takes over**, naming it, its resource and the channel it just moved you into — and, if you have allowed either, that it is broadcasting your position or may press your push-to-talk. The only sign before was a line in a settings panel nobody has open
- **Culled members are greyed out** in the member list and the mixer, with "out of earshot in the game". A game says who is in earshot by leaving everyone else out — which is how distance culling works, and also how a hostile one would silence a person. Switching the integration off hands everything back
- **The voice bar says when the game is holding your microphone**, in a different colour from a key you pressed yourself

### Fixed — three of these shipped with a passing test

- **The reverb was inaudible.** Its send used a constant lifted from Freeverb, which normalises an eight-comb bank differently; measured, the wet path sat about 35 dB under the dry at every setting — **−34.8 dB at level 3, now about −18.5**. The send is now normalised by the comb bank's own broadband gain. The old test asserted the energy was above 1e-6, against a value of 3.8e-3: three orders of magnitude of slack while nothing was audible. It now asserts a wet-to-dry ratio in dB
- **The underwater slider was an on/off switch.** Its cutoff swept from 22 kHz, so the first half of the travel sat above the voice band: steps 1 to 5 moved a 1 kHz tone by 0.83, 0.86, 0.93, 1.11 and 1.49 dB. The cutoffs are now solved backwards from the filter response for an even step, and **every notch moves it between 2.7 and 3.7 dB**
- **The effects panel's close button did nothing.** It sat inside the panel's drag header, whose pointer capture retargeted the click away from it. The panel is gone, and the UI test now drives every control with real mouse events instead of `el.click()`, which cannot see pointer capture at all
- **Per-user volume existed twice and disagreed.** The member menu and the panel each kept their own copy. There is now one store, and a test that fails if a second writer appears. Every lane setting goes through the same store, so the same guard covers the effects
- **Reverb and water were on a bus rather than on a lane.** They were applied once to the finished mix, which meant they could not be put on one person, and the microphone had a second, differently-shaped copy of them. Each lane now carries its own delay lines, the mix-wide pass is gone, and a game's `self.reverb` and `self.underwater` override every incoming lane for as long as it drives
- **A preset's first frame ramped its level** instead of starting at it, because the makeup gain was applied after the gain was primed. Caught by the cross-language pin
- **The mixer was unusable in a narrow window.** Its layout switched on the *window* width, but it lives in the centre column between the channel list and the member list — at 700 px that column is barely 300 px, so the desktop layout went into a third of the space it needs and strips ran off the side and painted over each other. It now switches on its own width with a container query, strips stack and scroll, and the fader takes a row of its own when there is no room beside it. The UI test grew lanes at 900, 700 and 600 px that measure the geometry: no strip outside the mixer, no two strips overlapping, the stack scrolling, and the fader at least 40 px each way
- **Turning placement off was a way to hear through walls.** Unticking *Hear people where they stand*, or being in a channel that is not positional, discarded the game's distance culling, its per-player volume and its muffling in one go — while the radio chain kept playing. Those settings take away direction and distance, which is what they are about; they no longer take away the game's judgement that somebody is behind a wall, or not in earshot at all
- **The reverb never went idle.** It reported "still audible" from its *settings* rather than from its tail, so a lane with the reverb turned up kept the mixer awake for ever and ran the comb bank on subnormals through every silence. It now answers with the tail, and zeroes its delay lines on the way out. The same rule now decides whether the bank runs at all: a lane whose reverb was turned back down, or that is only underwater, does not pay for four combs and two allpasses per sample — which it did for the rest of its life, and for the microphone's own lane that meant the rest of the session
- **A lost packet no longer squelched a radio in the browser.** A loss burst was counted as a pause, so the chain closed the transmission and opened it again on the next packet that arrived: two squelch bursts in the middle of a sentence a desktop listener hears whole
- **The microphone test's self-monitoring played the effect and nothing else.** It ran the old effect-only path, so the muffle, reverb and water you had set on your own lane were missing from the one place you can hear yourself before anybody else does — and in the browser it shared its filter state with the live sender, so transmitting during a test stepped the filters on every frame that went out
- **A game's first `hello` told its own socket it had been detached.** Joining the channel the `hello` named is a channel change, and the "a game stopped driving" event that follows dropped the user id the reply had just handed out: no speaking pushes, and `transmit` answered "send hello first", until the mod said hello a second time
- **A layer's delay could only ever grow.** Lowering `delay` mid-sentence left the line at the length it had reached, so the layer stayed late until the speaker paused
- **A channel change while a game was beaconing re-armed position sync in the new channel**, because the game's borrowed sharing was handed back after the change had switched sharing off, rather than before
- **The player's own meter was dead during the microphone test**, which is the one moment it matters: it polled the capture task's level, and the test refuses to run while the capture task does. It now follows the test
- **`proximity` was misreported to mods and never pushed.** A player with placement switched off was told `"3d"` — the exact field the docs tell a mod to read — and the field only ever appeared in a reply to `hello`, never when it changed. Both fixed, and the docs no longer claim effects are silent in a channel that is not positional, because they are not
- **A second microphone test inside a minute lost its first half-second**, because the sidetone restarted its numbering while the browser's mixer was still waiting for the next frame
- **A push-to-talk key bound to Ctrl+M muted the microphone it had just opened.** The two shortcuts had no idea the PTT binding existed
- The browser's mixer tab was missing from the type that lists mobile tabs, and the browser and Rust reverbs were pinned against different noise, different targets and a tolerance eight times wider. They are now measured the same way, against the same three numbers, to ±0.5 dB
- **The device pickers in Settings showed the system default**, not the device you had chosen — so the panel claimed you were on the default when you were not
- **The end-to-end browser test had never opened the Settings panel or a microphone test.** It now drives the whole audio setup — the meter, both ears, the mode — and the Settings panel, which is how a missing screen would have been caught in the first place
- **`npm run build` works again on a distribution that ships FFmpeg 9.** `ffmpeg-next` was pinned to 8.1, which cannot compile against FFmpeg 9: its enums grow variants the crate's exhaustive matches do not cover, so the build died in fourteen screens of `non-exhaustive patterns` inside generated bindings, minutes in, with nothing in it naming FFmpeg. Arch moved to 9.0 on 3 September and every native Linux build here has needed an `FFMPEG_DIR` pointing at an 8.x tree since. The pin is now 9.0, which builds against FFmpeg 9 **and everything older** — one pin for this machine, for the Ubuntu runner on 6.1 and for the Windows prebuilt on 8.1 — and needed no code changes. Every build path also checks the major before compiling now, the Linux one included, so the next FFmpeg major says so in a second rather than in C errors ten minutes in
- **A desktop binary built with a bare `cargo build` says so.** Without the Cargo feature `npm run build` passes, the UI is not embedded and the window loads the Vite dev server instead — with none running, the entire window is the browser's "Could not connect to localhost: Connection refused", while the app behind it runs normally and its game-SDK port answers. It looked like a broken app and was a build that was never finished; it now prints a line saying which build to run instead

### Removed

- The listener-wide room, and with it the `set_room_fx`, `set_sender_room` and `set_sender_effect` commands. Reverb and water are per lane now, and one command each way — `set_user_fx` and `set_mic_fx` — carries all four controls. The saved settings `room_reverb`, `room_underwater`, `mic_underwater` and `sender_effect` are replaced by `mic_effect`, `mic_muffle`, `mic_reverb` and `mic_water`; an older config loses whatever was set on the old room bus and starts clean
- The floating effects panel, its drag, its viewport clamping, and the per-user **range** and **ignore distance** controls. Distance and placement belong to the virtual room, which already owns them — having them in two places is what made them contradict each other. The `set_user_position` command keeps both arguments for the game SDK; nothing in the UI sends them now, so range stays at its 20 m default unless a game sets it

## [0.7.0] - 2026-09-09

Protocol version 7 — client and server must be updated together (a channel now carries a proximity mode and four options, and positions travel as a new encrypted media packet). A 0.5.x client connecting to a 0.7 server is told to update and stops reconnecting.

### Added — channel options

Four options per channel, in `channels.json` or through the channel's gear icon (its creator, or an admin; channels from `channels.json` have no creator, so those are admin-only). They are what an ingame roleplay channel needs, and they compose: see the `Ingame` entry in [channels.example.json](channels.example.json).

- **`hidden`** — the channel is not listed for anyone but admins. It can still be joined through an invite link or by the game SDK, so it is out of the way rather than locked
- **`anonymous`** — members see each other as `Guest-1234`, a fresh name each time they enter. **The substitution happens on the server**, in every message that carries a name: the member list, joins, chat, direct messages, pokes, invites and screen-share notices. No other client is ever told the real name, and you see your own pseudonym too, so you know what the others see. Admins see the real names, which is what makes moderating such a channel possible. Chat history is not handed over in an anonymous channel: the names in an archive sit inside the ciphertext, where the server cannot substitute them
- **`screen_share`** — `false` refuses sharing in that channel, and the button disappears there
- **`hide_members`** — non-admins get no member list and no head count, only whoever is speaking (for about ten seconds), so a voice can still be turned down without the room being a roster. Members still receive the list internally, because the encryption keys are exchanged per member

### Fixed

- A refused screen share no longer leaves the sharer permanently marked as sharing. The flag was set before the channel was even looked up, so any later refusal locked that session out of sharing until reconnect

### Added — proximity chat

- **A channel can place voices in space.** Its mode is `off`, `2d` (a floor plan) or `3d` (height counts too), chosen when the channel is created and changeable afterwards by its creator — or by an admin, which is also the only way to change a channel from `channels.json`, exactly as with their password. Set `"proximity": "2d"` on an entry in `channels.json` to have a room start that way
- **Voices are panned and attenuated on the receiving client**: the constant-power pan law browsers use for `StereoPannerNode`, the inverse distance model FMOD and TeamSpeak 3 use, Mumble's near-field bloom so someone standing on you does not spin around your head, and a fade over the last stretch of the range so a voice crossing it does not click. Gains ramp across each 20 ms frame; a source nobody placed sounds exactly as it did before, at unity on both channels
- The formula lives once per host — `crates/voipc-audio/src/spatial.rs` and `client/src/lib/spatial.ts` — and both assert the same golden table, so the desktop and the browser cannot drift apart. The browser check runs in the end-to-end test
- **The playback path is stereo end to end.** A mono output device gets the downmix, a surround device the front pair. **Android plays the downmix for now**: distance works there, panning does not
- **A virtual room** shows the channel on a top-down plan (plain SVG, no new dependency). Arrange everyone yourself and the layout stays on your machine; turn on *Sync my position* and you move only yourself while your position is broadcast to the channel. Presets: round table, class room with a presenter at the front, line, free placement. In a `3d` channel each avatar gets a height slider
- **Positions are as private as voice.** A shared position is one 39-byte AES-256-GCM packet under the channel key, relayed like a voice datagram: the server sees that a member is sharing a position and nothing else. It is re-sent once a second so a late joiner converges, at most ten times a second while moving, and the server drops it entirely in a non-proximity channel
- **Per-viewer choice for screen-share audio**: it can come from where the sharer stands or stay centred, toggled in the viewer's toolbar or in Settings. Spatial audio as a whole can be switched off per client, which matters on a mono headset or with hearing in one ear
- **A server-wide switch**: `proximity_enabled: false` in `server_settings.json` serves every channel as non-positional, refuses requests to enable it, and stops relaying positions
- **Try it without a second person**: Settings → Spatial Audio → *Test 2D* / *Test 3D* sends a synthetic voice circling you through the real mixer, with a live readout of where it is. Turning "Hear people where they stand" off while it runs is the A/B comparison. On desktop it needs a connection (it plays through the call's mixer); Android hears the distance but not left/right

### Added — a game SDK, as the open alternative to the TeamSpeak plugins

- **A game mod can drive the positions.** VoIPC opens a loopback WebSocket that a page inside the game runtime connects to, the way SaltyChat, YACA and TokoVOIP work — but with no plugin to install, no license server, and players addressed by their VoIPC user id instead of by matching nicknames
- One bulk update a few times a second carries the listener's pose and every audible player with their range, volume override, 0–10 muffling and mode. A player left out of the list is silent, which is how distance culling works in the plugins scripts already target. Radio, phone and megaphone audio is `mode: "radio"`, `"phone"` or `"direct"`, and the handshake's `capabilities` list says what a build actually renders
- **Radio and phone are real effects now**, not flat audio: `mode: "phone"` band-limits a voice to roughly 300–3400 Hz, and `mode: "radio"` adds drive, a faint hiss and a short squelch burst when a transmission starts and ends. Deterministic and click-free; the browser client has no SDK and renders both flat, which is what `capabilities` is for
- **Positions glide between updates.** A mod sending 4–10 times a second used to step the pan and the volume at exactly that rate; each player (and the listener's own pose and facing) now moves smoothly over the gap between updates. A jump of more than 50 m snaps instead, so a respawn does not sweep across the room
- **VoIPC pushes back**: `talk` for another player starting or stopping, `self` for the local player's speaking, mute and deafen, `user` for someone else's mute. Enough for a talking icon over a player's head. "Speaking" means voice actually going out, so push-to-talk and mute are reflected
- **`hello` now waits for the join.** It used to answer `ingame` before the channel was joined, so a wrong password looked like success and left distance culling armed with nobody driving it. A refusal is relayed verbatim: `could not join Ingame: incorrect channel password`
- **Off by default**, loopback only, and origins are checked: the game runtimes are allowed by prefix, `localhost` and `127.0.0.1` only as the exact host, and everything else is refused — a page served from `localhost.example.com` is an ordinary internet page that can reach a local port like any other. `hello.server` is required, so a mod cannot skip the wrong-server check by leaving it out, and the newest connection that completed a handshake owns the mix: a refused or stale socket can no longer clear a running game's positions on its way out
- After a VoIPC reconnect the mod's player ids belong to the previous session; VoIPC answers such an update with an error telling it to say hello again, instead of silently culling every speaker out of the mix
- **Hardened the socket**: a handshake must finish in 5 seconds, a silent socket is closed after 30, at most four are served at once, `Upgrade` and `Sec-WebSocket-Version: 13` are checked, client frames must be masked as the standard requires, and a first frame pipelined behind the upgrade request is no longer thrown away. A port that cannot be bound is reported in Settings instead of leaving the toggle on and nothing listening
- **A ready-made FiveM resource** in `sdk/fivem-voipc/`: state-bag identity, head-bone positions at 10 Hz, distance culling, muffling from vehicles, interiors and line of sight, and a voice-range key. Radio, phone and the talking overlay are left as documented stubs. `sdk/test-page.html` grew the channel field, the radio and phone modes, the build's capability list and a live "who is talking" line
- `docs/SDK.md` documents the protocol and the FiveM/alt:V/RAGE identity flow

### Fixed — hardening of the above, before it ships

- **The web client no longer wedges when a channel is created.** The session cached the channel-list array it also handed to the UI, so a later in-place update duplicated a channel; Svelte's keyed list threw inside its flush and every later update threw again, leaving the window dead. The event bus now hands out copies, and both list updates replace instead of appending blindly, which also covers the server's snapshot and broadcast racing on two simultaneous joins
- **Proximity chat now works on the desktop client at all**: the mixer only learned a channel's mode from the channel list and from later edits, never from joining one, so voices stayed flat and no position was ever shared. Joining also drops the previous room's placements, as the browser already did
- **Changing a channel's proximity no longer deletes its password.** Saving the settings dialog always rewrote the password with the empty field; it is now left alone unless you type one or tick *Remove the password*
- A dragged avatar sends at most ten positions a second on both clients, instead of one per pointer event — most of which the server dropped, the resting position among them
- A newly created mixer source no longer bursts at full volume for its first 20 ms: gains start at their target instead of ramping down from unity, so a locally muted or distant speaker stays quiet
- The browser client applies the saved spatial-audio settings on load, ignores non-finite positions (one NaN silenced a source for good), and the room view no longer keeps sharing your position after *Reset*, leaves a stale selection behind when someone leaves, or shows *Sync my position* as on when the toggle failed
- The room view now locks while a game drives the positions, which the game SDK had announced since the beginning with nobody listening

### Fixed — Android

- **A channel can be joined on a phone at all.** Joining is a double click, and the page is zoomable, so Android read a double tap as double-tap-to-zoom and never delivered the event — you could highlight a channel and nothing else. The channel row now opts out of that gesture
- **The Android build compiles again.** `tauri::Manager` was imported only on desktop, and the new game-SDK event publishers use it everywhere; nothing had compiled the Android target since that landed, because no CI job does. Verified end to end this time: built, installed on a phone, connected to a 0.7.0 server, joined a channel

### Fixed — older bugs, while we were in here

- **Muting or deafening yourself shows on your own row at once.** The marker in the member list only appeared after a channel switch, because the server deliberately does not send `UserMuted` back to the session that caused it and no client filled the gap; the toolbar button looked right the whole time, which is what made it confusing. Toggling from the Android notification now updates the button as well, which it never did
- **Firefox can share a screen or a window again.** The browser client asked for the shared screen's audio unconditionally, and Firefox — which has never implemented that capture (Mozilla bug 1541425) — answers by offering browser tabs and nothing else. It is no longer asked for there, and the share dialog says why and points at a Chromium browser for anyone who needs the sound

### Changed — build tooling

- `npm run release` no longer stops dead when Docker is missing. It falls back to a host build of the web bundle and the server, names the AppImage as the artifact it had to skip and says why it is worth having (the image exists to pin glibc 2.39 so one build runs everywhere), and warns that the host server is not the static musl one. `VOIPC_NO_DOCKER=1` takes that path on purpose
- The artifact summary lists what the run actually built. It used to print the whole `release/` directory, so last month's tarball was reported as fresh output
- `npm run version:check` now also covers the FiveM resource manifest and the two copies of the SDK's `state` example, which had been drifting by hand

### Fixed — CI, which had never finished a release

- **The Windows release job is the build that actually works.** It built natively on a Windows runner against FFmpeg from vcpkg — a path that shared no code with `npm run build:windows` and had never once succeeded. vcpkg follows FFmpeg head and is on 9.0.1; `ffmpeg-sys-next` 8.1 stops at libavcodec 62, so every attempt compiled for eight minutes and then died in the bindings, after a forty-minute FFmpeg build that a failing job never got to keep. Windows is now cross-built on Linux by the same task run at home, with FFmpeg pinned to 8.1 and its ABI major checked before anything compiles against it, and a small Windows job installs the resulting installer and checks the app starts. Only NSIS is built; the MSI bundle had never been produced anywhere
- **The Rust test job installs the client's dependencies.** `npm --prefix client test` was added as "no dependencies to install", which stopped being true when the store tests landed: they reach `svelte/store` through `room.ts` and `users.ts`, so on a runner's fresh checkout the step died instantly on `ERR_MODULE_NOT_FOUND`
- **`clang-cl` is no longer assumed.** Arch ships that name, Debian and Ubuntu ship only `clang` — and clang picks its cl driver mode from `argv[0]`, so the cross build links one itself instead of failing its tool check on a distribution it should support
- **Caches survive a failed job.** `actions/cache` only saves on success, which is why every red Windows run threw away the expensive part and started over; the caches that guard a long download or build now restore and save separately
- **A red build says what went wrong.** Reading Actions logs through the API needs admin rights on the repository even when it is public, so a failure was a black box to anyone without push access. Every build and test step now runs through `tools/ci-run.sh`, which repeats the tail of a failure as an annotation — those need no credentials at all. `test-web.sh` has done this for its browser lanes since 0.5.2
- **The Opus SIMD workaround reaches the build again.** `xwin-msvc-toolchain.cmake` disables Opus' SSE4.1/AVX dispatch paths, which clang-cl refuses to compile without a target-feature flag, and it was selected through an environment variable whose name contains dashes. That is not a valid shell identifier: `dash` drops such variables from the environment it passes on and `bash` keeps them, so the override survived on Arch (`/bin/sh` is bash) and silently vanished on an Ubuntu runner (`/bin/sh` is dash) — Opus then compiled its SSE4.1 sources and the Windows build died with four errors nobody could see. It now comes from `.cargo/config.toml`'s `[env]`, which cargo puts straight into the build script's environment with no shell in between, and the wrapper finds cargo-xwin's own toolchain through the variable cargo-xwin itself sets instead of reassembling the path. The Android task already used the underscored spelling and was never affected
- **The Windows smoke test looks where the installer actually puts the app.** It was carried over verbatim from the native-Windows job, which was skipped on every run it ever had, so it had never executed once: it looked for `VoIPC.exe` under `%LOCALAPPDATA%\Programs\VoIPC`, while Tauri's NSIS installs in currentUser mode to `%LOCALAPPDATA%\VoIPC\voipc-client.exe`. It now reads the install location and binary name back out of the uninstall key the installer writes, so it stays correct if those defaults change, and reports any failure as an annotation the way the Linux side does. Launching the installed app is reported but does not fail the job yet — nothing has yet observed a Tauri window surviving on a runner session

### Testing

- The spatial maths is asserted along a full 2D and 3D trajectory in both languages, not just at a few fixed points, and the browser copy is checked in the end-to-end run
- `npm test` in `client/` runs the browser-side unit tests on Node's own runner (no new dependency)
- `test-ui.mjs` drives the real Svelte UI in a headless browser — creating a proximity channel, arranging the room, joining with a second client, changing the mode — and fails on any uncaught error. The end-to-end script runs it in its Chromium lanes; it reproduces the wedging bug above on the unfixed code

## [0.5.2] - 2026-09-08

Protocol version 5 — client and server must be updated together (one QUIC connection per client, media headers without the UDP token, loss reports, the share's codec). A 0.4 client that connects to a 0.5.2 server is told to update and stops reconnecting, and so is a build from the unreleased 0.5.0/0.5.1 trees: they speak protocol 5 but without the codec field, which the server checks by exact version match.

### Added — screen sharing in every browser

- **Any browser can watch a screen share.** A share now states its codec (`StartScreenShare`), the server hands it to each viewer when they start watching, and the viewer builds its decoder from that. Desktop sharers encode **H.264 by default**, which every client decodes — Firefox included, and Chromium on Linux, neither of which has ever had an HEVC decoder in WebCodecs. H.265 stays available under Settings → Screen Share for rooms where everyone watches from a desktop client; a viewer that cannot decode a share's codec is told which codec it is and that the sharer can switch, instead of being left with a black frame
- **Browsers can share their screen.** `getDisplayMedia` → WebCodecs → the same encrypted fragments the desktop client sends, one QUIC stream per frame. VoIPC picks the codec by actually encoding a frame with it: Chromium shares H.264, Firefox falls back to VP9 because its WebCodecs H.264 encoder reports support and then refuses to encode ([Bugzilla 1918769](https://bugzilla.mozilla.org/show_bug.cgi?id=1918769)). Desktop audio comes along where the browser offers a track (Chromium for tabs and system audio; Firefox on Linux offers none). The frame clock runs in a Worker, so a share keeps its frame rate while the tab sits in the background — where a sharer's tab lives, and where page timers are throttled to about one tick per second
- The browser share honours the same viewer-count gating, keyframe requests and quality ladder as the desktop sharer, and drops a frame rather than sending one too big for the 255-fragment wire format (WebCodecs has no VBV)
- Encoders and decoders are wired for H.264, H.265, VP8 and VP9 across all three clients — FFmpeg on the desktop, MediaCodec on Android, WebCodecs in browsers
- **The end-to-end browser test now shares and watches a screen.** `BROWSER_ALICE` / `BROWSER_BOB` pick the engine per side, so one run covers Chromium sharing to Firefox and the next covers the reverse; all four pairings pass. An animated canvas stands in for the display, so headless runs need no real capture
- Windows builds now install FFmpeg with `x264` alongside `x265` (`.\setup.ps1`, and the cached vcpkg build in CI); Linux gets libx264 with the distribution's libavcodec

### Added — a default server for demo builds

- `VITE_DEFAULT_SERVER=host[:port]` at build time pre-fills the connect dialog, so a build handed to someone points at your relay from the start. Unset — as in every tagged release — the dialog starts at `localhost:9987` in the desktop app and at the page's own origin in the browser. Works for the desktop, web, Android and Docker builds; the release workflow takes it as an optional `default_server` input when run by hand (see BUILDING.md)

### Changed — native clients over QUIC
- **Desktop and Android clients now connect over QUIC (WebTransport), the endpoint the browser client already used.** The TCP control connection and the raw UDP media socket are gone: control messages travel on one bidirectional stream, voice and screen-share audio as QUIC datagrams, and every video frame on its own unidirectional stream — in both directions, so the server relays the same thing for every client. TLS 1.3 only
- **One UDP port for everyone.** The QUIC endpoint listens on `udp_port` (default 9987, same number as the page's TCP port); `web_port` and UDP 9988 are gone (an old `server.toml` with `web_port` still loads, the key is ignored). Native clients ask for the operator certificate by TLS server name and pin it on first use exactly as before — existing pins keep working; browsers keep getting the short-lived hash-pinned certificate on the same endpoint
- **NAT rebind, keepalive and dead-UDP detection replaced by QUIC.** Connection migration survives NAT mapping changes and address changes (Wi-Fi roams), keepalives are QUIC's, and a blocked UDP port now fails the connect with a clear error instead of leaving a session that is silently mute and deaf. The `udp_token` / address-learning machinery, the loopback bridge for browser sessions and the dead-UDP toast are removed; the status-bar latency comes from QUIC's own RTT estimate
- **Media headers shrink by 8 bytes** (voice 17 → 9, video 23 → 15, screen audio 21 → 13 plus 2 for the key id when encrypted): the UDP token they carried no longer exists. The server checks that a packet's session id is the sending connection's own instead
- Disconnecting closes the QUIC connection explicitly so the server frees the username immediately
- The `voice_load` example drives QUIC clients and sends encrypted voice (it used to send plaintext, which the server drops); the TCP `test_client` example is gone

### Added — screen-share congestion control
- **Viewers report frame loss to the sharer every 2 s** (native and browser viewers alike) and the sharer steps its encoder down a ladder — 60%, 40% and 25% of the configured bitrate, with the frame rate halved on the two lowest rungs — instead of answering loss with ever more keyframes. A sharer whose own uplink queue backs up counts that as loss too. After 30 s without loss it climbs one rung back. Level changes are logged
- **Only a majority of the viewers steps a share down.** Reports are counted over a 2 s window against the current viewer count, so one viewer on a bad link (or one lying about it) no longer costs everybody else quality
- **The sharer also watches its own QUIC path**, which viewer reports cannot see: once a second it compares lost packets against packets sent and the round-trip time against the session's minimum, and treats ≥1% loss or a doubled RTT as congestion. The send queue is half as deep as before (about a second of video), so backpressure is reported sooner instead of hiding a growing backlog
- Keyframe requests are now capped per share rather than per viewer: one relayed request per second however many viewers ask, which ends the keyframe storms a crowded share used to trigger

### Changed — screen-share bandwidth and latency
- **A periodic keyframe every 4 s instead of every second**, roughly a quarter less video bandwidth at 1080p30. Video travels on reliable QUIC streams, where loss no longer breaks the decoder chain, so the periodic keyframe is only a safety net — and every viewer joining a share now gets one on the spot (still at most one per second per share), rather than only the first
- **Video fragments are relayed and decoded as they arrive.** The server and both clients used to read a whole frame's stream before parsing it, so every hop added the frame's full transmission time — 35 ms for a delta frame and up to 300 ms for a keyframe on a 5 Mbps link

### Security
- **A QUIC connection slot is only spent once the client's address is validated.** The slot used to be taken on the first packet and held for the whole 10 s handshake window, so spoofed source addresses could pin all 256 of them and lock everyone out. Unvalidated sources now get a Retry first, which costs one extra round trip on a first connect

### Fixed — Android
- **The Android app started and immediately died.** The native library needs the NDK's C++ runtime (the audio layer is C++) but never declared it, and Android's loader resolves only what a library declares — so `dlopen` failed with `cannot locate symbol "__cxa_pure_virtual"` before the first screen was drawn. Shipping `libc++_shared.so` inside the APK was not enough. The build now links it, and the Android build task refuses to package a library that does not
- **Watching a screen share showed "Waiting for video stream..." forever.** Frames were being received and decoded the whole time; the viewer converted them to RGBA and the JPEG encoder rejects an alpha channel ("does not support the color type `Rgba8`"), so every frame was dropped on the way to the screen. It converts to RGB now
- **A share that was not a multiple of 16 wide decoded sheared or stretched.** The decoder is configured before the first frame with a 1920x1080 guess, and on a device that does not report a stride, that guess survived as the row stride of a 720p picture. The stride now follows the real size, and the codec's crop rectangle is applied, so a 854-wide share is shown as 854 and not as the padded 864
- The connect dialog on Android and Windows offered `tauri.localhost` as the server, the app's own internal webview origin. It offers `localhost` again; only the browser client fills in the page's origin

### Fixed
- **A kicked or banned client is told why again.** Ending a session waited for whichever of its legs finished first, and on a kick that is always the media relay, so the control leg was cut off while it was still delivering the reason. The client showed a plain "connection lost" instead of the kick message, most of the time in Firefox and occasionally in Chromium
- Screen-share and voice relay no longer take a detour through a loopback UDP socket for browser sessions
- The web client says so when the browser has no WebCodecs audio decoder, instead of staying silent as if nobody were talking; the H.265 probe also accepts the `hvc1` spelling of the codec, which some browsers advertise instead of `hev1`
- Firefox is now covered by the browser end-to-end test (`BROWSER=firefox ./test-web.sh`): voice, chat, direct messages, invites, history and admin kick all pass on Firefox 155

## [0.4.0] - 2026-09-04

Protocol version 4 — client and server must be updated together (client-generated media keys, nonce domain separation).

### Added — web client
- **VoIPC runs in the browser.** Point a browser at `https://your-server:9987` and you get the same app: channels, voice, E2E chat, DMs, pokes, and screen-share viewing. No install, no extension. The server binary embeds the web client, so hosting it is not a separate deployment
- **Same crypto as the native clients** — the Signal Protocol (libsignal) and AES-256-GCM media encryption are compiled to WebAssembly and run in the page. The server relays the same encrypted bytes it relays for desktop clients and can read no more than before
- **HTTP/2 and WebTransport, no HTTP/1** — the page is served over HTTP/2 on the existing TLS port; control messages travel on one WebTransport (QUIC) stream and media as QUIC datagrams, with each video frame on its own stream. The TLS listener now offers only `h2` to browsers, so HTTP/1 requests are refused during the handshake. The WebTransport endpoint listens on UDP `web_port` (default 9988; `0` disables the web client) with a short-lived certificate the server generates and rotates itself and publishes by hash to the page — operators configure nothing beyond opening the port
- **Browser media pipeline** — Opus encode/decode and H.265 decode via WebCodecs, capture and mixing in AudioWorklets with the same 20 ms clock and jitter buffer as the native mixer. Where a browser cannot decode H.265 (Linux browsers today) watching a share says so instead of showing a black frame; voice and chat work everywhere
- **Not in the web client:** sharing your own screen, the pop-out viewer, global hotkeys, the tray, and the encrypted chat vault (browser chat is in-memory only). Everything else is the desktop feature set. Needs Chrome 97+, Edge 98+, Firefox 130+ or Safari 26.4+ (WebTransport and WebCodecs)
- Notification sounds in the browser: built-in tones per event (Settings → Sounds), no files needed; phones other than Android (iPhone, iPad) get the mobile layout
- `build-web.sh` builds it (wasm + Vite + server), `test-web.sh` runs a headless two-browser end-to-end check of voice, chat, DMs, invite links, history hand-off and an admin kick, and `./release.sh` now also emits `release/VoIPC-web-<version>.tar.gz`

### Added — moderation without accounts
- **Admin sessions.** Any connected user can log in with the server's admin token (status bar → shield). Set `admin_token` in `server.toml`, pass `--admin-token`, or export `VOIPC_ADMIN_TOKEN`; without one the server prints a fresh random token in its log at every start (like a TeamSpeak privilege key). Admins are visible to everyone (shield badge), can kick users from any channel or from the server, and ban an IP for 1 h, 24 h or until restart. Bans live in server memory only, apply to TCP and WebTransport connections alike, and can be lifted from the admin panel. Three wrong tokens disconnect the session
- Kicks and bans carry a reason; the client shows it and does not auto-reconnect afterwards

### Added — onboarding
- **Invite links**: `https://your-server:9987/#channel=<name>[&password=…]`. Opened in a browser it lands in the web client with the channel pre-selected and joins it right after connecting; the desktop connect dialog accepts the same link. The fragment never leaves the browser (not sent to the server, not in its logs). *Copy invite link* sits in the channel-list header; the password rides along when your session knows it, otherwise the joiner is asked
- **Channel history for newcomers**: on joining a channel, one member hands you the last 50 channel messages over your pairwise Signal session (end-to-end; the server relays ciphertext between members only). They appear above a "shared by …" divider and are deduplicated against what you already have. Opt out under Settings → Data. Direct messages are never shared

### Added — UI
- **Saved servers** — the connect dialog keeps a list of saved servers (★ Save); click an entry to connect
- **Fullscreen screen-share viewing** — button or double-click, in both the in-app viewer and the pop-out window
- **Microphone test** — level meter in Settings → Audio Input, works without joining a call
- Errors are now surfaced as toasts (connection-loss reason, kick/shutdown message, device/channel/chat failures) instead of silently landing in the console
- Auto-reconnect keeps trying for 5 minutes (was 30 seconds) — survives Wi-Fi roams and laptop sleep; Cancel still available

### Added — quality of life
- **System tray** — closing the window now hides to the tray and the call keeps running; tray menu offers Show/Hide, Toggle Mute, Toggle Deafen, and Quit (Quit actually exits)
- **Desktop notifications** — DMs and pokes show an OS notification while the window is unfocused (first launch asks for permission); DMs also flash the taskbar like pokes
- **Global mute/deafen hotkeys** — optional system-wide hotkeys (Settings → Global Hotkeys) that work while unfocused or in the tray, using the same evdev/rdev machinery as PTT
- **Mic input gain** — capture-side gain slider (0–400%) next to the output volume; applies live, also visible in the settings mic test
- **Voice quality indicator** — the status bar shows packet-loss percentage next to the ping (colored: <1% normal, 1–5% orange, ≥5% red), fed by the jitter buffer's conceal counts
- **Dead-UDP detection** — if keepalive Pongs stop for 35 s while TCP stays up, a sticky warning explains that voice/UDP is blocked (firewall/NAT) instead of silent mute/deafness; clears itself on recovery
- **Chat next to screen share** — watching a share no longer replaces the chat: it appears in a collapsible pane under the video (desktop)
- **Copyable links in chat** — URLs in messages are highlighted; clicking opens a copy dialog with the URL preselected (links never open a browser directly)
- **Skippable chat vault** — the first-run encrypted-history setup can be skipped ("don't save chat history"); chat then stays in memory only. Re-enable under Settings → Data
- Version-mismatch errors now say which version the server runs and that the client needs updating

### Changed — screen share encoding performance
- **Windows builds now include hardware H.265 encoders** — vcpkg FFmpeg is installed as `ffmpeg[x265,nvcodec,amf,qsv]`, enabling NVIDIA NVENC, AMD AMF, and Intel QuickSync (previously every Windows user encoded on the CPU with libx265). NVENC/AMF load from the GPU driver at runtime; QSV ships the Intel oneVPL dispatcher DLL. Re-run `.\setup.ps1` to pick up the new features
- Encoder rate control: VBV (`maxrate`/`bufsize`) is now set on all encoders so keyframes stay under the 316 KB UDP fragmentation ceiling (previously oversized keyframes were truncated, corrupting the stream); hardware encoders get an explicit 2-second GOP instead of the FFmpeg default IDR-every-12-frames; `forced-idr` ensures app-requested keyframes are real IDRs; libx265 `keyint` follows the actual frame rate instead of hardcoded 30
- Fixed Intel QuickSync producing no video: the frame converter now outputs the encoder's pixel format (NV12 for QSV) instead of always YUV420P
- Fixed keyframes being silently discarded on Linux under send backpressure — `Handle::try_current()` fails on the dedicated encode thread, so the fragments were dropped and the viewer stayed frozen. The encode thread now waits for channel room in a loop that stays interruptible by the shutdown flag, so a congested uplink cannot outlive a stop/switch and strand the pipeline
- Linux capture now paces to the requested frame rate — compositors running at high refresh (e.g. 144 Hz) no longer drive capture/encode at full refresh for a 30 fps share
- Windows capture loop paces at the top of the loop, so capture errors no longer busy-spin at 100% CPU
- Frame converter is rebuilt when the source resolution changes (window resize / portal renegotiation no longer garbles or crops the stream)
- Capture buffers are recycled between capture and encode threads (previously the steady state allocated a full frame per capture, ~110 MB/s at 1080p30)
- The media-key mutex is no longer held across fragment/encrypt/send, removing a contention path that could stall voice while sharing
- 60 fps shares get +50% bitrate (previously 60 fps used the same bitrate as 30, halving per-frame quality)
- Server per-session video rate limit raised from 120 pkt/s (~1.2 Mbps — silently dropped most of a 3–5 Mbps stream and caused keyframe-request storms) to 1200 pkt/s burst 400 (~12 Mbps ceiling); note this raises the per-session UDP forwarding ceiling accordingly
- `pipewire` crate bumped 0.8 → 0.10 (0.8 fails to build against libclang ≥ 19)

### Changed — voice pipeline & network resilience
- **Clocked voice mixer** — remote voice and screen-share audio are now decoded and mixed on a 20 ms clock (per-user jitter buffer → Opus decode → per-user gain × master volume → single playback ring) instead of each UDP packet racing to push PCM directly into playback. Fixes garbled audio when several people talk at once and gives screen-share audio jitter/reorder protection
- **Opus in-band FEC** — a lost voice packet is now reconstructed from the FEC data carried by the packet that follows it, falling back to packet-loss concealment only when the next packet is also missing
- **Adaptive jitter buffer** — buffering delay grows under observed late packets (40 ms → up to 160 ms) and decays after quiet periods; sender-restart and large sequence jumps resync quickly instead of playing seconds of concealment noise
- **Audio device hot-recovery** — capture and playback streams are rebuilt automatically when a device dies (unplugged headset, default device change); the UI shows an error toast while retrying and a restored toast on success. Output device changes now apply live without reconnecting
- **Non-48 kHz devices work** — capture and playback resample to/from the device rate (previously such devices played pitch-shifted audio or failed); WASAPI loopback screen-share audio is resampled too
- **NAT rebind** — the server re-learns a session's UDP address when its NAT mapping expires and reopens on a new port (previously voice died until a full reconnect); a UDP keepalive every 10 s keeps mappings alive through silent channels
- **Real latency display** — the ping shown in the status bar is now a true UDP round-trip on the media path (previously it compared the server's clock against the client's, showing clock skew)
- Voice nonce sequence persists across PTT presses (an AES-GCM nonce could previously repeat after a restart of the counter)
- Server relays voice packets without re-parsing the payload and no longer holds the channel lock across sends (a join/leave can no longer stall voice for everyone)
- Speaking indicators are edge-triggered (one event per talk burst instead of one per packet)
- Connect has a 10 s deadline per phase (TCP, TLS, auth) — a black-holed host no longer pins the reconnect loop and its Cancel button for minutes
- The TCP reader times out after 150 s without data (two missed server pings), so a silently dead path (Wi-Fi roam, laptop sleep, NAT expiry) triggers auto-reconnect instead of a frozen session
- The UDP receiver survives `recv` errors (Windows reported `WSAECONNRESET` after any ICMP unreachable and voice died for the rest of the session)
- Concurrent connects (reconnect loop vs. manual connect) are serialized; the loser's tasks no longer leak
- A second `connection-lost` during a reconnect (server shutdown is followed by the socket closing) no longer hides the reconnect overlay while the retry loop keeps running; cancelling a reconnect discards an attempt that was already in flight
- Signal state is reset on every connect. Identities are ephemeral by design; keeping the store across a server restart made libsignal reject peers whose reassigned user id had belonged to someone else
- TOFU pins are keyed by `host:port` (two self-signed servers on one machine no longer read as a MITM of each other) and can be forgotten from the connect dialog after a legitimate certificate change
- Server per-IP connection cap raised from 5 to 10: a browser holds two slots (the HTTP/2 page connection and the WebTransport session), so the old cap allowed only two web users behind one NAT

### Security
- **Media keys never touch the server.** Until now the server generated every channel's AES-256-GCM key and sent it to each joiner over TLS, so a server operator could decrypt all voice, video and screen-share audio despite the "blind relay" claim. The first member of a channel now generates the key on the client; existing members hand it to each joiner over their pairwise Signal session (`DistributeMediaKey`, which the server relays without being able to read). The server-issued `ChannelMediaKey` message is gone. Re-keying when a member leaves is not implemented yet (the server stops relaying to them; on-path capture of later packets would still decrypt) — planned as a follow-up
- **Fixed AES-GCM nonce reuse across media streams** — voice, screen-share audio, and video encrypt under the same channel key but kept independent sequence counters, so talking while screen-sharing produced identical key+nonce pairs on different plaintexts. The packet-type byte now domain-separates the nonce, and screen-share frame/audio counters persist across shares instead of restarting at 0. Old and new clients cannot decrypt each other's media — update all clients together
- **No plaintext media, ever.** Voice, video and screen audio were sent unencrypted whenever no media key was installed (e.g. the moment after a channel switch in voice-activation mode), and receivers accepted plaintext packet types even with a key present. Senders now drop frames until a key is installed (the UI shows a warning if that takes more than 2 s) and both the server relay and the client receiver drop the plaintext types
- **UDP source check on the client.** The receiver accepted datagrams from any address; anyone who learned the client's endpoint could inject packets or spoof keepalive replies. Only packets from the server's UDP address are processed
- **Relay no longer leaks `udp_token`.** Every forwarded voice/video packet carried the sender's secret UDP token in its header. Combined with the new NAT rebind, a channel member behind the same public IP (CGNAT, office NAT, shared VPN exit) could rebind — hijack or black-hole — another member's voice. The server zeroes the token before forwarding
- **Server hardening:** TLS handshake timeout (idle TCP sockets could hold all 256 connection slots forever); a malformed frame length now disconnects instead of growing the read buffer without bound; control-message sends are non-blocking so one client that stops reading can no longer stall broadcasts (and, through DashMap shard locks, the whole server); a failed `Authenticated` write no longer leaks the reserved username/session; pre-key bundle requests are rate-limited (one user could drain anyone's one-time pre-keys in seconds); pokes share the chat rate limit; keyframe requests are capped at ~1/s per viewer and only honoured from actual viewers of that share (previously a viewer could force ~50 IDRs/s onto a sharer); a kicked user's screen-share state is torn down like on leave (a kicked viewer kept receiving video)
- **Client:** a client-forged UDP Pong is no longer relayed as voice (it spoofed RTT/keepalive on every receiver); peer text is escaped before it reaches OS notification bodies (freedesktop daemons render markup)

### Fixed
- A rejected channel join (wrong password, channel full) no longer drops the current channel's media key and channel state — the switch is applied only once the server confirms it. Previously voice went silent until the next successful channel change
- Tray *Toggle Mute* / *Toggle Deafen* did nothing (event names didn't match the listeners)
- Voice-activation / always-on mode did not restart the microphone after a reconnect
- Releasing the PTT key while focus was in the chat box left the microphone open
- Switching between sharers could freeze the video until the next keyframe (screen-audio packets updated the sharer tracker without resetting the frame assembler)
- The sticky "UDP blocked" warning survived a successful reconnect
- Global PTT (evdev): unplugging the last keyboard made the listener spin at 100 % CPU and flood the log; PTT is released if it was held at that moment
- Server: the auto-delete timer aborted its own task, sometimes cancelling the `ChannelDeleted` broadcast; unanswered invites of users who disconnected stayed in the invite list forever
- Auto-connect never fired for users who skipped the encrypted chat vault (it waited for an unlock that could not happen)
- Removed dead code: `ts3_bridge.rs` (uncompilable), Signal state persistence (`persistence.rs`, never called), two unused Tauri commands
- Dropdown menus rendered with a native white background and gray text on Linux — WebKitGTK ignores themed `<select>` styling unless `appearance: none` is set; all selects now render dark with a custom chevron
- The client crashed on startup when no appindicator library was installed (libappindicator-sys panics on load) — the tray is now optional: without it the app logs a warning and closing the window quits instead of hiding to tray
- The client crashed on NVIDIA + Wayland ("Gdk Error 71 dispatching to Wayland display") — WebKitGTK's DMA-BUF renderer is now disabled by default (`WEBKIT_DISABLE_DMABUF_RENDERER=1`, overridable via the environment)
- `setup.sh`/`build.sh`/`dev.sh` only worked on Ubuntu/Debian: setup.sh now also supports pacman (Arch), the build scripts use the npm-installed tauri CLI (`npx tauri`) instead of requiring a global `cargo tauri`, and the bindgen include path is derived from `gcc -print-file-name=include` instead of a hardcoded Debian path; `release.sh` fails fast with a clear message when docker is missing
- `android-build.sh` had another machine's SDK path hardcoded (`ANDROID_HOME=/home/lukas/...`) plus a Debian-only `JAVA_HOME` and a global `cargo tauri` dependency — it now honors `ANDROID_HOME`/`ANDROID_NDK_HOME`/`JAVA_HOME` from the environment, auto-detects them from common install locations (newest installed NDK wins), uses the npm-installed tauri CLI, errors clearly when something is missing, and parses `debug|release`/`--target` in any order; it also sets `CMAKE_POLICY_VERSION_MINIMUM=3.5` so libopus configures under CMake 4
- **Added `android-setup.sh`** — one-command Android bootstrap for a fresh machine: installs commandline-tools, platform + build-tools (following `compileSdk` from the tauri-generated gradle file), the pinned NDK, a bundled Temurin JDK 21, accepts licenses, and adds the Rust cross-compile targets; re-runnable, everything env-overridable
- **Added the missing `ndk-arm64-toolchain.cmake`** — `android-build.sh` always referenced it but the file was never committed, so Android builds failed on any machine but the original one (libopus configured with no compiler); it's a thin wrapper over the NDK's official toolchain pinning `arm64-v8a` / `android-26`

## [0.3.0] - 2026-04-19

### Added
- **Android app** (Tauri 2 Mobile) — full mobile client: Oboe audio capture with RNNoise, `VoiceService` foreground service, volume-key PTT, tabbed mobile UI, `MobilePTT.svelte`, speakerphone toggle, and `android-build.sh` producing universal debug/release APKs
- **Persistent channels** — server can load a `channels.json` defining long-lived rooms (name, description, password, max_users); plaintext `password` fields are SHA-256-hashed on first load and the file is rewritten atomically (`channels.example.json`, `crates/voipc-server/src/channels.rs`)
- **TOFU certificate pinning** — `TofuCertVerifier` in the client pins self-signed cert fingerprints per host on first connect
- **IPv6 support** — client address parser accepts `[host]:port`, rustls `ServerName` uses `IpAddress` for IP literals, server UDP socket binds dual-stack when `host` is IPv6
- **XDG-compliant data directory** — `settings.json` and `chat_history.bin` moved to `~/.config/VoIPC/` (Linux) / `%APPDATA%/VoIPC` (Windows); legacy files next to the executable are migrated on first launch (fixes AppImage where the exec dir changes on every run)
- **Chat history setup flow** — `ChatHistorySetup.svelte` + configurable `chat_history_path`, so users can pick where the encrypted archive lives
- **Server connection limits** — global cap (256) and per-IP cap (5) on TCP connections
- **UDP rate limiting (server)** — per-session token-bucket rate limiters on voice and video packets
- **Graceful shutdown (server)** — Ctrl-C broadcasts `ServerShutdown` to all connected clients before the accept loop exits
- **Android runtime permission prompts** — `RECORD_AUDIO` requested at startup; JS-side toast feedback on denial via `__voipc_permission_denied`
- **Security audit documents** — `audit-desktop-todo.md`, `audit-server-todo.md`, `audit-android-todo.md` tracking findings and fixes

### Changed
- UDP address-cache hits now re-verify `udp_token` on every packet (closes spoof-based session hijack); sessions are bound first-address-wins
- Sender-key and media-key distribution verify both sender and recipient are channel members before the server relays
- `TofuCertVerifier` keys the pin store by canonical lowercase DNS name or standard IP string instead of the rustls `Debug` format (cross-version stable)
- Video packet parser rejects `fragment_index >= fragment_count`, zero-fragment packets, and unknown packet types
- Frame assembler and jitter buffer use wraparound-safe distance checks for `u32` sequence / frame-id overflow
- PTT "held" detection re-verifies the main key (not just modifiers) and the Linux evdev loop re-enumerates devices when keyboards are hot-plugged
- Signal Protocol tracking state is cleared on disconnect and reset on reconnect (prevents stale sessions from surviving a reconnect)
- Windows WGC screen capture now reuses the staging D3D11 texture across frames and only reallocates when dimensions/format change
- Opus encoder returns an error instead of panicking when the PCM frame size is wrong
- Config directory creation falls back to the OS temp dir instead of panicking when `~/.config` is unavailable
- Poisoned-mutex recovery (warn + `into_inner()`) applied consistently across client-side locks
- Android `MainActivity` sets `MODE_NORMAL` + speakerphone on by default for VoIP calls; `network_security_config.xml` restricts cleartext traffic

### Fixed
- IPv6 literal addresses were rejected by the old `host:port` splitter
- Chat history and settings were lost on AppImage upgrades because the exec dir changes each run
- Various DM/poke edge cases around reconnect — Signal state was not cleared, causing sender-key mismatches on re-established sessions

## [0.2.0] - 2026-02-16

### Added
- **Poking** — encrypted poke notifications, with popup UI and sound alert
- **Config persistence** — all settings saved to `settings.json` in the VoIPC data directory (`~/.config/VoIPC/` on Linux, `%APPDATA%/VoIPC` on Windows)
- **Configurable notification sounds** — per-action enable/disable and volume control for channel switch, user join/leave, messages, pokes, and disconnect
- **Auto-reconnect** — exponential backoff with visual reconnection overlay on connection loss
- **Docker release build** — `Dockerfile.release` and `release.sh` produce a static server binary (musl) and portable AppImage client
- **UI overhaul** — centralized icon system (`Icons.svelte`), design tokens in CSS, redesigned VoiceControls, UserList, ChatPanel, ChannelList, and SettingsPanel components
- **Server-client version check** — server validates client `app_version` during handshake and rejects incompatible clients
- **Global Push-to-Talk keybind** — PTT hotkey via `rdev` crate works system-wide, even when the app window is unfocused; configurable from settings
- **Windows screen capture improvements** — desktop/window source picker UI, hot-swap source selection, fix for GPU adapter mismatch in DXGI capture

### Fixed
- Receiving DMs and pokes in channel 0 (off-by-one in channel membership check)

### Changed
- Removed plaintext `SendChannelMessage` and `SendDirectMessage` protocol variants — all messages are now exclusively end-to-end encrypted
- Added `SendPoke` / `PokeReceived` protocol messages (encrypted via Signal Protocol)
- Added `app_version` field to the protocol handshake message
- Build scripts updated (`build.sh`, `build.ps1`, `dev.sh`, `dev.ps1`)

## [0.1.0] - 2026-02-15

Initial public release.
