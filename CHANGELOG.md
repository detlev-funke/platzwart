# Changelog

All notable changes to Platzwart. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/). A version is named
by the date and time it was made, as `YYYY.MMDD.HHMM`: 2026.1205.1523 is
5 December 2026, 15:23 (without leading zeros, as Cargo wants them: 5 January,
9:30 is 2026.105.930). The version is set once for all crates in the
workspace's `Cargo.toml`; Platzwart shows it at the bottom of the settings and
in the file properties of `platzwart.exe`.

## [Unreleased]

## [2026.1213.1430] – 2026-12-13

### Added

- **Archives locked with a password.** Platzwart reads ZIP archives
  encrypted with ZipCrypto or AES (128, 192 or 256 bits) and 7z archives
  encrypted with AES-256, also those whose file names are encrypted.
  Extracting one asks for its password first, in a dialog that says how
  the archive is encrypted; nothing is written while it asks, not even
  the folder of its own. The password is checked against the archive's
  own checksums, not only its short check value (a wrong one that
  ZipCrypto lets pass, one in 256, is caught too): a wrong one asks
  again, "Cancel" or Esc leaves that archive as it is and extracts the
  others. A password entered is kept for this session only, in memory –
  never written anywhere – and is tried first on every other locked
  archive: ten archives with the same password ask once. The preview
  lists a locked archive as before, a line above the table saying how it
  is locked; one whose names are encrypted shows "Enter password …" (the
  preview never asks by itself), and once it is entered, what it holds.
- **Test archive.** A new entry in the context menu of archives (one or
  several selected) reads each archive through and checks every file's
  checksum, writing nothing, as 7-Zip's "Test" does. It runs as an
  operation that pauses and cancels like extracting, and a locked archive
  asks for its password the same way. The status line tells whether the
  archive is intact (its files and size) or which file is damaged and
  how; of several archives, whether all are intact, else which are not.
- **Compressing with a password of the archive's own.** In "Compress to
  archive…", "Password" now locks a ZIP or 7z itself instead of sealing it
  with GnuPG: no `.gpg`, and GnuPG need not be installed. ZIP offers
  AES-256 (recommended; opens with 7-Zip, WinRAR and here) or ZipCrypto
  (weak, but every unzip opens it, Windows Explorer too); 7z uses AES-256
  with the key derived as strongly as 7-Zip does, and encrypts the file
  names too unless that box is unticked. tar.gz and tar.zst have no
  encryption of their own: there "Password" still seals with GnuPG. The
  password still needs 8 characters, typed twice, and is remembered for
  this session only, so the new archive opens here without asking.
- **Quick access unfolds like the rest of the folder tree.** An entry
  with folders shows ▸: a click on it, a double-click or → unfolds the
  folders below the entry, with sizes, sorting, search hits, dragging and
  the context menu as anywhere in the tree; ← folds them and goes back up
  to the entry. The entry itself shows its folder's size beside its name
  (or what the folders are sorted by), as every folder in the tree does,
  once that part is scanned. What is opened inside an entry – by a
  double-click or Enter in the list, the breadcrumbs, Up, the treemap –
  is shown and selected there, below the entry one went in by, as
  Explorer does, and no longer unfolds "This PC" down to the folder's own
  place; a folder outside the entry is shown in its own place as before,
  and so is a path typed into the address bar or picked below it. Back
  and Forward and each Files panel remember where their folder was shown.
  Unpinning an entry selects the folder that was shown below it in its
  own place.
- **What changes on disk, file by file.** Beside "Recent folders" in the
  folder tree a second column, "Recently changed", lists the files that
  changed last outside Platzwart (as the watcher sees them); a click shows
  a file in its folder, selected. System files (Windows, Program Files,
  AppData, Temp, $Recycle.Bin, pagefile.sys …; on macOS /System,
  ~/Library, .DS_Store …; on Linux /proc, /tmp, ~/.cache …) never show
  there. A gear beside the title offers a filter of one's own, the
  changes per second beside the title, and the new **Changes** panel
  (also under View, and a click on "Recently changed" opens it). The
  panel counts from the moment it opens, up to 500 files (the one changed
  longest ago goes), system files only when let in there: kind of
  change, size, created, last change, how often – and which program has
  the file open, with how much that program writes per second (in all:
  exact where it writes only this file; asked while the file changes, no
  administrator rights needed; what the system writes for a program –
  through a file mapping, or a virtual disk of Hyper-V – is not seen,
  which would need administrator rights). The same table as elsewhere:
  sort, filter by value, move a column by dragging its title,
  double-click to show the file; the file selected shows in the preview
  and the details until something else is selected in the list.
  "Pause" stands the table still and counts nothing until resumed;
  "Reset" counts anew; its own exclusion chips (as in the
  search, remembered apart) leave files out. The menu of a file, in the
  column and in the panel, leaves out that file or its folder: a chip
  with the whole path, as `C:\Daten\Cache/` may be typed too. On Linux
  and on USB drives only folders shown are watched, so changes elsewhere
  are not seen there.

- **Updates from within Platzwart.** When the settings menu (the gear)
  opens, Platzwart asks GitHub in the background whether a newer release
  is published – once, not again for 12 hours (15 minutes after a failed
  try), never holding up the menu. If there is one, a new row at the
  bottom of the menu says "Update to … available", with "What's new" (the
  release page) and "Install". Installing downloads the package for this
  system as an operation that pauses and cancels like the others, picks
  up where a broken connection left off, and uses it only once its size
  and SHA-256 match the release's: the checksum GitHub gives and the
  package's `.sha256` file must agree. Then the new program takes the old
  one's place – on Windows the running `platzwart.exe` is renamed aside
  (and removed at the next start), on Linux the `platzwart` of the
  tar.gz replaces the running one, on macOS the `Platzwart.app` of the
  disk image replaces the bundle, its signature checked and the
  quarantine flag removed – and "Restart now" starts it, not while an
  operation still runs in any window. A Platzwart installed from the
  `.deb` downloads the checked package into Downloads and opens it with
  the system's software installer. One in a folder it may not write to,
  one from another package manager, a build of your own and, on macOS,
  an app run from where it was downloaded show the release page only.
  Offline, or when GitHub limits requests, nothing is shown. The requests
  carry nothing about you, only `Platzwart/<version>` as user agent.
  "Look for updates when this menu opens" turns the check off.

### Changed

- All tables now look like the Files panel: the Changes panel, what an
  archive holds in the preview, the rename list and the files in the way
  of an extraction use its text size and row height (the Changes panel
  and the archive had smaller text, the rename list larger text, and all
  three lower rows). Zooming with Ctrl + mouse wheel makes all of them
  larger or smaller alike.
- Exclusion chips with a whole path – `C:\Daten\Cache/` for that folder,
  `C:\Daten\Notiz.txt` for that file – now work in the folder tree, the
  search, the lists and when packing an archive too: only that folder
  (with all it holds) or that file is left out, not others of the same
  name. A wildcard stands for one part of the path (`C:\Daten\*\Cache/`),
  and the last part of a path decides whether it is a folder or a file
  (`C:\Da.ten\Cache` is a folder).
- Subst drives remember the same way where one went in: Back and Forward
  and switching Files panels show a folder below the subst drive again.
  A path typed into the address bar is now shown in its own place, also
  when it lies below the subst drive selected.
- With several archives selected, the context menu offers "Extract here"
  and "Extract to “*\”" – each archive into a folder of its own, named
  after it, as 7-Zip says it – also on another entry of the selection.
  Before, the menu named only the archive clicked, and nothing on an
  entry that is no archive. For one archive it now reads "Extract to
  “Fotos\”", as in the menu after dragging with the right button.

### Known limitations

- **macOS:** Not yet tried on a Mac – built and checked only. The
  context menu has no "Share" and no tags, and of the Quick Actions only
  those made as workflows (Automator, Shortcuts saved as such) – not the
  Finder's own ones (Rotate, Markup, Create PDF) or those of app
  extensions. The Finder's Cmd+V copies what was cut in Platzwart (it has
  no cut); its ⌥⌘V moves it. Without the permission to control the
  Finder, what went to the Trash has no "Put Back" in the Finder, and
  undo needs macOS to let Platzwart into the Trash (it may want Full
  Disk Access).
- **Linux:** PDFs and videos preview as one picture (the first page, a
  frame), not page by page or played. Under Wayland a window opened for
  a later start can come up without focus. Without XWayland the file
  clipboard reaches other programs only where the compositor has data
  control (KDE Plasma, the wlroots desktops; GNOME starts XWayland when
  asked).
- **Updates:** Updating from within Platzwart was tried on Windows;
  on macOS and Linux only the tests have run it so far.
- **Network:** Folders on the network and on network drives are not
  watched; changes made by others only show up after F5.

## [2026.1211.2325] – 2026-12-11

### Added

- **Pause and cancel what runs in the background.** Deleting, copying,
  moving, packing, extracting and the search through contents show in
  the status bar with a bar of how far they are and buttons to pause,
  resume and cancel; with more than one, the oldest is shown and "+N"
  tells how many more. A click on it opens a dialog listing them all,
  one below the other, each with its own buttons. Paused, the work waits
  at its next stop – between two entries, within big files too when
  packing, extracting or copying on Linux – without using the processor.
  Cancelled, what is done stays done: what went to the Recycle Bin is
  brought back with Ctrl+Z, what was deleted for good stays gone (a
  folder may be left half empty); a copy or move stopped part way
  removes the file it was writing, keeps what arrived, and Ctrl+Z takes
  that back – a move between drives leaves the original of the entry it
  was working on whole. On Windows moving to the Recycle Bin now stops
  between entries and shows how far it is; copying and moving stay in
  Explorer's window, which has its own pause and cancel – the status
  bar lists them and says so.
- **A hex view in the preview.** Files with no other preview show their
  bytes instead of "No preview": 16 a row, the offset, the bytes in hex
  in two groups of eight, the same as characters (`·` for what is no
  printable ASCII; zero bytes dimmed). Only what is shown is read, in
  blocks on a background thread, so even files of many gigabytes scroll
  at once, to the end too. A click selects a byte, Shift+click or
  dragging a range; the arrow keys, Page Up/Down and Home/End (with Ctrl:
  start and end of the file) move, with Shift they select. Ctrl+C copies
  the bytes selected as hex, Ctrl+A selects all, Ctrl+G or the field at
  the top goes to an offset typed in hex. The line below tells the
  offset and value of the byte selected, or the range, and the size.
- **Preview, text or bytes.** Three buttons at the top right of the
  preview, beside the one for full screen, switch what it shows of a
  file: its preview (a picture, rendered Markdown, a previewer, an
  archive's table …), its text – the source of what is rendered, a binary
  file's characters – or its bytes in hex. The choice stays for the next
  files shown in that preview; it replaces the switches "Rendered /
  Source" and "Formatted / Original". Over a previewer's window (PDF,
  Office) the buttons have a strip of their own: the window used to cover
  the full-screen button.
- **Text shows how it is written.** The bar above it tells the encoding
  – another can be chosen for the file shown (UTF-8, UTF-16, the Windows
  code pages, ISO 8859, KOI8-R, Shift_JIS, GBK, Big5, EUC-KR, DOS 437
  and 850) – and how its lines end (CRLF, LF, CR or mixed). A button
  wraps the lines or not, for the next files too.
- **Large text whole.** Text beyond 8 MB (or the size set for the preview)
  is no longer cut off: a line view shows all of it, read-only, its lines
  counted on a thread while the first ones can be read already. Only the
  rows shown are read from the file, so its size does not matter. Keys,
  clicks and the bar beside it work as in the hex view; Ctrl+C copies the
  lines selected. A binary file's characters (the "Text" button) are shown
  there too, whole, control characters as dots.
- **A map of the whole file beside the bytes.** The bar beside the hex
  view shows each block of the file (at most 4096): on the left its entropy
  (light: one value over and over, dark: compressed or encrypted), on the
  right the kind of byte most of it is made of – zero bytes, FF, text,
  control characters, bytes 80–FE. The pointer on it tells the block's
  offsets, entropy, χ² (whether it looks random, which tells encrypted
  from compressed data), its kind and its most frequent values. Worked out
  on a thread: the start of each block first, then the blocks whole; on a
  network drive the samples only. A map read is kept for the file as it
  is and shown again at once.
- **Text can be edited in the preview.** Text shown as it is (not rendered
  or laid out) can be typed into and saved with Ctrl+S or the button in
  the bar – as it was written: the same encoding, byte order mark and
  line breaks (new lines get the file's own). It is saved on a thread, by
  way of a new file that then takes the old one's place (on Windows with
  its attributes, rights and creation time), so a failure leaves the old
  file whole. Once typed into, the preview pins itself and its tab shows
  a dot; the panel's keys (F, Space, ^, 1–9) are letters there. Changed by
  someone else meanwhile, the file is not overwritten unasked; unchanged
  here, it is read anew. Unpinning, closing the preview or the window
  with changes not saved asks first. Text that would not be written back
  byte for byte, files that may not be written and text beyond 8 MB stay
  read-only, and say so.
- **macOS: Ctrl+Z brings back what went to the Trash, and "Properties"
  shows the Finder's info.** Deleting moves files and folders to the
  Trash through the Finder – so its "Put Back" works for them too – and
  Platzwart notes where each one landed; undo puts them back where they
  were. What cannot go back (its folder is gone, its name is taken)
  stays in the Trash, to be undone again. "Properties" opens the
  Finder's "Get Info" window. macOS asks once whether Platzwart may
  control the Finder; without that permission the system moves them to
  the Trash itself (the Finder's "Put Back" is then not offered for
  them) and undo moves them back by name, and "Properties" asks the
  Finder's "Show Info" service. Not yet tried on a Mac.
- **macOS: copying and cutting files to paste them.** Ctrl+C and Ctrl+X
  put files on the pasteboard as the Finder does – the Finder pastes them
  with Cmd+V, and Platzwart pastes what was copied in the Finder. The
  Finder has no cut, it moves with ⌥⌘V ("Move Item Here"): so does
  Platzwart now – ⌥⌘V moves what is on the pasteboard, copied in the
  Finder or anywhere –, and what was cut in Platzwart moves when the
  Finder pastes it with ⌥⌘V (with Cmd+V it copies). The
  clipboard card names the pasteboard's types (`public.png`,
  `public.html` …) and shows their content. Not yet tried on a Mac.
- **macOS: the Finder's icons.** Files, folders, drives and apps show
  the icons the Finder shows (drawn sharp for Retina screens) instead of
  Platzwart's symbols; an app shows its own, also in the programs added
  to the context menu, which are named as the app names itself. Not yet
  tried on a Mac.
- **macOS: thumbnails from Quick Look.** The tiles show the pictures the
  Finder shows in its large views – photos, the first page of a PDF or a
  document, a frame of a video – made by the Quick Look extensions
  installed for each type, else the Finder's icon. The preview shows such
  a picture of files it has no other preview for. Not yet tried on a Mac.
- **macOS: "Open with", Quick Actions and Services in the context
  menu.** The context menu of files and folders has the Finder's "Open
  with": the apps that open them, the default one first, each with its
  icon. "Open with …" shows the system's chooser of an app. Below it
  "Quick Actions" (made with Automator or Shortcuts as workflows) and
  "Services" offer what takes the files chosen – "New Terminal at
  Folder" for a folder, say –, without those switched off in System
  Settings › Keyboard › Keyboard Shortcuts › Services. Not yet tried on a
  Mac.
- **macOS: the network.** The tree has "Network" on macOS too: the
  computers that announce file sharing (Bonjour – Macs, NAS, Samba
  servers), the Windows PCs and those with a share mounted, their shared
  folders, and the folders in them. A share is mounted as the Finder's
  "Connect to Server" mounts it – with the password of the keychain, else
  macOS asks with its own login dialog – and lies in `/Volumes`; no
  permission to control the Finder is needed. A computer that lists its
  shares only after a login asks with Platzwart's; "Remember in the
  keychain" keeps it there. Not yet tried on a Mac.
- **macOS: Quick Look in the preview.** PDFs, Word, Excel and PowerPoint
  files, Pages, Numbers and Keynote documents, videos and sounds show in
  the preview as Quick Look shows them – pages to scroll, videos to play –
  hidden while a menu or dialog is open over it. Not yet tried on a Mac.

### Changed

- **Text in other encodings.** The preview and the content search read
  UTF-16 files without a byte order mark too, and text that is not UTF-8
  in the system's code page (Windows-1252 in Western Europe, Windows-1252
  on Linux and macOS): umlauts of old files no longer show as `�`. A file
  with a broken byte among many valid characters stays UTF-8. What has
  more than 1 % control characters in its first 8 KiB counts as binary
  data, as one with a NUL byte there did already.

- **Faster checks.** The checks on GitHub keep the dependencies they built
  after a run that failed too, so a check that stays red no longer builds
  them all again every time, and build them anew when the build settings
  change, not in every run after; one that hangs ends after an hour. The
  tests build Platzwart's own crates without optimizing them and with
  line numbers as their only debug information, the dependencies with
  none: after a small change in the GUI its tests are built again in
  about 30 s instead of 90, after one in the core all of them in 30 s
  instead of two minutes, and the tests run as fast as before. The build
  folder for the tests shrinks to a fraction of its size.

### Fixed

- **Photos no longer stay unread while a list sorts by them:** A photo
  wanted again while it was being read – the list sorting anew as the
  first ones came – was read twice, and the second reading made the
  first unknown again: sorted by "Date taken", a photo could stay among
  those not read until the list was drawn again. What is read is now
  kept only as it was asked for: read twice, nothing changes; read
  before the file changed, it is read again. On the way, the checks on
  Linux: tests of the folder tree and of Undo across drives no longer
  assume Windows' names – there names count with their case, and
  folders are not listed by name.

- **The checks on macOS:** A test still expected macOS to have no icons,
  no file clipboard and no "Open with" menu, which it has now; it runs
  only where there is no backend. The test of pausing an archive no
  longer loses the race against zstd and 7z, which take whole chunks of
  the file ahead of their work: zstd gets a file larger than it can take
  at once, and a try in which the pause came after everything was taken
  is made again.

- **The checks on Windows and Linux:** The test of pausing an archive
  no longer guesses how long what was on its way when the pause came (a
  chunk being compressed, slowly on a busy machine) takes to arrive: the
  progress of packing and extracting now tells when the work stands at
  its next check, and the test waits for that. The test of deleting for
  good while paused likewise waits until the entries are counted.
  On Linux the checks no longer stop when a package source the runner
  brings besides Ubuntu's fails (packages.microsoft.com answered 403).

### Known limitations

- **macOS:** Not yet tried on a Mac – built and checked only. The
  context menu has no "Share" and no tags, and of the Quick Actions only
  those made as workflows (Automator, Shortcuts saved as such) – not the
  Finder's own ones (Rotate, Markup, Create PDF) or those of app
  extensions. The Finder's Cmd+V copies what was cut in Platzwart (it has
  no cut); its ⌥⌘V moves it. Without the permission to control the
  Finder, what went to the Trash has no "Put Back" in the Finder, and
  undo needs macOS to let Platzwart into the Trash (it may want Full
  Disk Access).
- **Linux:** PDFs and videos preview as one picture (the first page, a
  frame), not page by page or played. Under Wayland a window opened for
  a later start can come up without focus. Without XWayland the file
  clipboard reaches other programs only where the compositor has data
  control (KDE Plasma, the wlroots desktops; GNOME starts XWayland when
  asked).
- **Network:** Folders on the network and on network drives are not
  watched; changes made by others only show up after F5.

## [2026.1211.1752] – 2026-12-11

The packages of 2026.1211.1705 were never published – its Mac disk
image failed to build. This version brings all of it (see its entry in
CHANGELOG.md: more than one preview with pins, dragging with the right
mouse button, the overwrite dialog for extracting, logins for network
shares, copying and moving on macOS, quieter scrollbars) and these
fixes.

### Fixed

- **The checks and the Mac package of 2026.1211.1705:** on Linux and
  macOS clippy refused two helpers only the Windows tests use; on
  GitHub's Windows two tests compared the shell's long folder names with
  the runner's %TEMP% in 8.3 short names (`RUNNER~1`); and the Mac disk
  image failed with "No space left on device" – hdiutil guessed its size
  too small. It is now given the size: the content's, a fifth more and
  20 MB.

### Known limitations

- **macOS:** Not yet tried on a Mac. Still missing there: system icons,
  the file clipboard (copying and cutting files to paste them), the
  properties dialog, preview handlers and thumbnails, the Explorer
  context menu and restoring from the Trash.
- **Network:** Folders on the network and on network drives are not
  watched; changes made by others only show up after F5.

## [2026.1211.1705] – 2026-12-11

### Added

- **More than one preview, each with a pin.** The "+" in a preview's
  tab row (or "Another preview" in the View menu) opens another one, as
  a tab where the Preview panel is. The file selected goes to the
  preview clicked or brought to the front last; a pinned preview keeps
  what it shows and the files go to the unpinned one used last – with
  all pinned, none changes. Unpinned, a preview follows again. The
  previews and their pins, with the files they keep, come back with the
  layout at the next start.
- **Dragging with the right mouse button asks what to do,** as in
  Explorer. Let go on a folder – in the list, the tiles or the folder
  tree – and a menu offers: copy here, move here, create shortcuts here
  (links on Linux and macOS), and for the archives among what was
  dragged "Extract here" and "Extract to “fotos/”" – for several
  "Extract to “*/”", each into a folder of its own. On Windows the menu
  also has what installed programs add to Explorer's menu for such a
  drop (7-Zip, WinRAR, Git …), and files dragged in from Explorer or the
  desktop with the right button get the same menu; dragged past the
  window's edge, Explorer asks where they land. Cancel, Esc or a click
  elsewhere do nothing. A right click without moving still opens the
  context menu – now as the button goes up, as in Explorer.
- **Extracting asks before files are replaced.** Where "Extract here"
  would put files where files of the same name are, a dialog lists them
  first: name, size and date in the archive, what is there (older, newer
  or the same date, and its size), the folder it goes to and the
  archive. It sorts by a click on a title, filters by value on a
  right-click, and its columns are dragged wider or fitted like those of
  the other tables. "Skip all" leaves what is there, "Replace all"
  writes over it, "Keep both" gives what comes out a free name with a
  number ("Bericht (2).txt"), and "Replace checked" replaces only the
  rows checked – the box in the title checks all rows shown. Cancel
  extracts nothing. A replacement is written beside the file first and
  only then put in its place, so a broken archive leaves the old file;
  a folder in the way always stays. What is replaced cannot be undone –
  Ctrl+Z takes back what is new.
- **Back and Forward list where they go.** Held down a moment – or
  right-clicked, or with Shift+Alt+← and Shift+Alt+→ – Back and Forward
  open a list of the folders they lead to, the nearest first. Below each
  folder stands what was searched for and filtered while it was shown:
  the words, the chips, the search options, a list from the details
  panel, the exclusions. The folder chosen (with the mouse or the arrow
  keys and Enter) opens in a new pinned tab, with that search and those
  filters again; the way back and forward stays as it was. A click still
  goes one step.
- **Checks on macOS too:** the workflow that runs clippy and all tests for
  each push to `main` and each pull request now runs them on a Mac as
  well (macos-15), beside Windows and Linux. Until now macOS was only
  built for a release. On the way: a helper only Windows and Linux use
  is left out on macOS (clippy counts it unused there), and two tests
  press the text field's own keys, Cmd on a Mac (select all, undo).
- **macOS: drives with their size and what is free,** as on Linux: the
  start volume (its APFS container's space, as Finder tells it) and the
  volumes in /Volumes; network volumes are not asked. Not yet tried on a
  Mac.
- **macOS: copying and moving files.** Files and folders dropped on a
  folder – from Finder or within Platzwart – are copied or moved, and
  undoing a move to another drive moves them back; until now all of this
  failed on a Mac. As on Linux, Platzwart does the work itself, without
  Finder's dialogs: a name already taken gets a free one (`a (2).txt`),
  nothing is replaced, and the first error ends it. Pasting with Ctrl+V
  still waits for a file clipboard on macOS. Not yet tried on a Mac.
- **Linux: previews of PDFs, videos and the like.** A file the preview
  shows no other way (no text, image, office document or archive) shows
  the picture the desktop's thumbnailers make of it, large – a PDF's
  first page, a frame of a video, a photo in a raw format – where before
  there was only its name and "Open". The picture is kept in the shared
  thumbnail cache.
- **Linux: the file clipboard without XWayland.** On a Wayland desktop
  with no X server, files copied or cut in Platzwart reach the other
  programs through the compositor's data control (ext-data-control,
  else wlr-data-control: KDE Plasma, Sway, Hyprland and the other
  wlroots desktops), in the forms the file managers use; files copied
  there paste in Platzwart, the clipboard view lists its forms, and
  changes are noticed. GNOME has no data control, but starts XWayland
  for Platzwart, as before.
- **Linux: thumbnails of videos and documents** no file manager has made
  yet are made now, as the desktops make them: by the thumbnailer service
  (tumbler, Xfce's) where it is there, else by the thumbnailers the
  desktop has installed (ffmpegthumbnailer, Evince, LibreOffice … – those
  GNOME runs). They go into the shared thumbnail cache, so the file
  managers have them too, and the next start finds them at once. A file
  nothing can be made for is not tried again while Platzwart runs.
- **Logging in to computers in the network.** A share – or a computer's
  list of shares – that wants a user name and password asks for one, as
  Explorer does: `DOMAIN\user` too, and "Remember" keeps it where the
  system keeps such passwords (Windows: the Credential Manager; Linux:
  the keyring, where GVfs and the file managers find it too). A login not
  taken is asked for again; once it is taken, the window goes on to the
  folder it wanted. Windows keeps the login for the session (one per
  computer), Linux for the run of Platzwart. Shares are now checked
  before they are read, on a thread, so a share the user may not read
  says so instead of showing up empty.
- **Linux: the network.** "Network" in the folder tree lists the computers
  that announce shared folders on the local network (NAS, Samba servers,
  Macs – found through Avahi), the Windows PCs – found as Windows finds
  them (WS-Discovery) – and those with a share mounted already. A
  computer lists its shares (through GVfs, or `smbclient`); a share opened
  is mounted by GVfs – with the passwords the desktop keeps, else as guest
  – and read from there, so its files can be opened, copied and dragged
  like any others. `smb://server/share` and `\\server\share` can be typed
  into the address bar.
- **Linux and macOS: dragging out of every view.** Files and folders dragged
  out of the window from the list, the tiles or the folder tree can be
  dropped in the file manager, a mail or any program – on Linux under
  Wayland and now under X11 too. Under X11 a picture of the files goes
  beside the pointer, as on Windows: the first ones' icons (or
  thumbnails) stacked, with their number in a badge when there are more
  – see-through where a compositor draws the screen, else cut to the
  icons' shape.
- **Size on disk:** A column of its own in the file list (and a line in the
  details): what a file really takes on the drive – whole clusters, so a
  small file takes more than its size, a compressed or sparse one less, a
  file kept only in the cloud nothing. Folders add up what lies below
  them, while searching what the matches take. The scan reads it with the
  listing of each folder, at no extra cost. Very small files live inside
  the file table of NTFS; for them the drive reports a few bytes (Explorer
  shows 0). The index takes 8 bytes more per entry for it.
- **The folder tree sorts by size on disk** if chosen in its sort menu,
  and shows those sums beside the folders.
- **Compressed files and folders are blue,** as in Explorer – in the list,
  as tiles and in the folder tree. Their size stays the uncompressed one;
  what they take is in "Size on disk". Hard links still count under each
  of their names.
- **A context menu on the empty area of the file list** – below the rows,
  between the tiles: "New" (folder, text document …), paste, console and
  terminal there, copy path, rescan and properties, all for the folder
  shown.
- **A context menu on the empty area of the remote list** too: "New
  folder", "Read again" and "Copy as path" for the host's folder shown.
- **The remote list sorts by its columns:** a click on "Name", "Size" or
  "Date modified" above the rows sorts by it, another click the other way
  round; folders stay first, as in the Files panel. Search hits on the
  host sort by their path.
- **Back and forward in the remote panel:** arrows in its toolbar, Alt+←
  and Alt+→, and the mouse's side buttons go through the host's folders
  opened, as in the Files panel.
- **Rubber-band selection in the remote list:** dragging from the empty
  area below the rows marks a range, as in the Files panel; a click there
  lets go of the selection (with Ctrl it stays and the range comes on top).
- **Dragging out of the remote panel downloads:** entries dragged from the
  host onto a folder in the Files panel or the folder tree, or onto the
  Files panel's empty area, are downloaded there – folders with all they
  hold, a selection as a whole. A plain press on a selected row now keeps
  the selection so it can be dragged; letting go selects the row alone.
- **Copy and paste between the remote panel and the Files panel:** Ctrl+C
  in the remote list puts the selection's paths on the clipboard; Ctrl+V
  in the Files panel then downloads those entries into the folder there
  (as long as nothing else was copied since). Ctrl+V in the remote list,
  or "Paste" below its rows, uploads the files copied locally. Ctrl+X
  there copies too – nothing is taken off the host, nor off the drive when
  local files cut are pasted on the host.
- **Linux: copy, cut, paste and move files.** Platzwart copies and moves
  itself there, without dialogs: a name taken gets a free one
  (`Bericht (2).txt`), nothing is ever replaced, links stay links, and a
  move to another drive is a copy, then a delete. Files go on the
  clipboard the way Linux file managers put them there
  (`x-special/gnome-copied-files` for Files/Nautilus, Nemo, Caja and
  Thunar; `text/uri-list` with Dolphin's cut mark), so copy and paste
  work in both directions; Wayland desktops hand the clipboard on through
  XWayland. Without an X server the files stay on Platzwart's own
  clipboard. Renaming never replaces anything, in one step where the file
  system can (`renameat2`).
- **Linux: open, show in the file manager, properties, terminal.** Files
  open with `xdg-open`, in their own folder. "Show in File Manager" asks
  the desktop's file manager over D-Bus to show the entry selected
  (`org.freedesktop.FileManager1` – Files, Dolphin, Nemo, Caja, Thunar);
  where none answers, its folder opens. "Properties" shows the file
  manager's dialog and is left out of the menus where there is none.
  "Open terminal" starts the desktop's own terminal (Console, Ptyxis,
  GNOME Terminal, Konsole, Xfce's …, else the one Debian and Ubuntu have
  chosen) in the folder. "Open with", Explorer's menu entries, the
  preview handlers, Win+E and "Open folders with Platzwart" stay
  Windows-only and are not offered.
- **Linux: drives and the user's folders.** Besides `/`, "This PC" lists
  sticks and disks under `/media`, `/run/media` and `/mnt`, network
  mounts (NFS, SMB, SSHFS …) and CDs, with capacity and free space; each
  is scanned on its own – network and optical ones when opened – and left
  out of the scan of `/`, as are snaps and containers' layers, so nothing
  is counted twice. The user's folders are found by the names the desktop
  gave them (`~/Schreibtisch`, `~/Dokumente` …, from `user-dirs.dirs`).
- **Linux: thumbnails in the tiles.** The pictures the desktop's file
  manager has made – of videos, PDFs, photos, whatever it has a
  thumbnailer for – come from its cache (`~/.cache/thumbnails`), as long
  as the file has not changed since. Images the cache has nothing for are
  read from the file, turned upright as their EXIF says; nothing is
  written to the cache. URIs of files are now written the way GLib does
  (the cache finds files by that text).
- **Linux: icons from the icon theme.** Files, folders and drives show
  the icons of the theme the desktop uses – Adwaita, Breeze, Yaru,
  Papirus … (from KDE's settings, the desktop's settings manager or
  GTK's), with the themes it builds on and `hicolor` behind it. A file's
  type comes from its name, as the desktop knows it (shared-mime-info);
  drives are disks, sticks, network shares or CDs. Tiles show the icon at
  their size where there is no thumbnail. SVG icons are drawn sharp at
  any size.
- **Linux: one Platzwart for all windows.** A later start (from the menu,
  a folder opened with Platzwart, the terminal) hands its folder to the
  Platzwart running, which opens a window for it – the windows share one
  index, as on Windows. Through a socket in the user's runtime folder,
  one per display; a Platzwart that crashed does not stand in the way,
  and "Restart now" waits for the one before to end.
- **Linux: "Open with…"** shows the desktop's own chooser of programs
  (through the desktop portal, as GNOME, KDE and others offer it) and
  opens the file with the one picked. Where no portal runs, the entry is
  left out of the menu.
- **Packages for Linux (x64):** Each release brings
  `Platzwart-<version>-linux-x64.deb` for Debian and Ubuntu (`sudo apt
  install ./…`) and `Platzwart-<version>-linux-x64.tar.gz` for any other
  distribution: unpacked, `./platzwart` starts it and `./install.sh` adds
  it with its icon to the application menu (`~/.local`, or a prefix such
  as `/usr/local`). Both need glibc 2.35 or newer (Ubuntu 22.04, Debian 12,
  Fedora 36 and later). The window carries the id `platzwart`, so the
  desktop shows it with its icon and the menu entry. The third-party
  notices now list the crates of the Linux build too.
- **Checks on every push:** A workflow runs clippy and all tests on
  Windows and Linux for each push to `main` and each pull request.
- **An archive's table filters by its columns' values:** In the preview
  of an archive, a right-click on a column's title – name, folder, type,
  size – opens the same table of values as in the file list: each value
  with how many entries have it, a search field and a checkbox in each
  row; the table follows each check at once. Names are offered by their
  first letter, sizes in ranges. The line above the table says how many
  entries of how many are shown. A long archive's values are counted on a
  thread.
- **"Rename many" filters its table by the columns' values:** A
  right-click on a column's title – current name, new name, folder,
  status – opens the same table of values: with the status chosen, say,
  only the entries that will be renamed are listed, or only those that
  cannot be. The filter stays while the rule is typed; other entries start
  without. The line below the table says how many rows are shown;
  renaming still takes all entries.
- **The remote panel filters by its columns' values:** A right-click on
  "Name", "Size" or "Date modified" above a host's list opens the same
  table of values – names by their first letter, sizes in ranges, dates
  in Explorer's groups ("Today", "Last week" …). The list follows each
  check at once, the folder or the search hits alike; the filter stays
  from folder to folder, as in the Files panel, and the status line says
  how many entries are shown. Long lists are counted on a thread.
- **The clipboard's forms filter by their columns' values:** In the card
  the clipboard field unfolds, a right-click on "Format", "MIME type" or
  "Size" above the forms opens the same table of values; checked, only
  those forms are listed – the images, say, or the text forms. The filter
  stays when the clipboard changes.
- **The folder tree filters by its value column:** A funnel beside the
  sort button in the tree's tab row opens the same table of values for
  the column beside the folders' names – their sizes or file counts in
  ranges, their dates in Explorer's groups, as the folders are sorted.
  Checked, the folders below the drives with other values are left out,
  with all they hold; the tree follows at once. Sorted by something else,
  the column shows other values and the filter is lifted. With many
  folders unfolded the values are counted on a thread.

### Changed

- **A panel's buttons sit right of its tabs.** Where several panels share
  a place, the pin of a Files panel or a preview (and the preview's "+")
  stood at the left, before the tabs; now they follow the tabs, beside
  the tab they belong to.
- **Scrollbars are paler until the mouse is on them:** At rest a
  scrollbar's thumb is lighter (in dark mode darker) and draws less of
  the eye; under the mouse and while dragged it has its full color, as
  before.
- **Shift+Enter in a dialog is Enter:** It does the button that is marked
  – the main action, or the one marked with ←, → or Tab. Who deletes for
  good with Shift+Del often still holds Shift for the Enter after it;
  until now nothing happened then. In a one-line text field it does the
  main action, as Enter does; a text area keeps Shift+Enter as its line
  break.
- **A column's value filter is a table:** A right-click on a column's
  title in the file list – a folder, the flat list, a search's matches –
  opens a table of the column's values with how many entries have each,
  a search field above it that narrows the values, and a checkbox in each
  row: several values can be chosen at once, and the list follows each
  check at once. A click on "Name" or "Count" sorts the table by it,
  another the other way round. The checkbox in the head chooses all
  values shown, Enter after a search exactly those found, "Show all"
  none. All values are offered, not only the 40 most frequent. A long
  list's values are counted on a thread instead of step by step in the
  window. Filtered by what photos tell, the photos are read and the list
  filters anew as they come.
- **The index can be read by threads:** Long work on it – searching,
  sorting, counting – can run beside the window instead of in it. While
  such a thread reads, what scans and other programs changed waits a
  moment; the window never waits for it.
- **A search by name follows changes without searching everything again:**
  the index notes which folders' entries came, went or were renamed, and
  a search looks at just those – instead of the whole drive each time
  something changed on it. Only after very many changes at once, or
  other exclusions, does it search all of it again.
- **Searching runs beside the window:** Finding the matches, bringing
  them up to date as the drive changes, and what the views need of them
  (the folders on the way, the sums per folder) happen on a thread; the
  window stays free – dragging, scrolling, typing – and says "Searching …"
  until they come. A new search replaces one still running. The list is
  built once per result instead of twice. A wide search over "This PC"
  with a flat list used to hold the window for about a second each time
  something changed on the drive.
- **Lists are built beside the window:** From 2,000 entries on – a
  big folder, a flat list of a drive, a wide search's matches – the file
  list gathers, filters and sorts them on a thread; also when sorted by
  what photos tell (date taken, camera, size in pixels), which sorts
  anew whenever more of them have been read. Meanwhile it shows what it
  showed (in the old order, after sorting anew), or nothing if it shows
  another place now. A flat list of all files no longer walks the drive
  in the window either. Selected entries stay selected when the matches
  change, as long as they are still among them.
- **"Details" counts beside the window, and only when it is shown:** Its
  figures (files, sizes, types, the largest files) are counted on a
  thread – while the old ones show dimmed – and not at all while the
  panel is closed or behind another tab. Counting all of C: took about
  an eighth of a second in the window, every second while a scan ran.
  The tables it offers ("All files", a type's files) are gathered on a
  thread too.
- **The layout is written once it settles:** Dragging a dock's edge
  wrote `layout.txt` at every step; now it is written once the layout
  stays as it is for a second, on a thread – and whatever is still
  unwritten as the window closes or Platzwart quits. An older layout is
  never written over a newer one.
- **Context menus open at once:** If Explorer's entries for what was
  right-clicked are not read yet, the menu no longer holds the window
  for up to 1.2 seconds waiting for them: it opens right away with
  Platzwart's own entries and "Explorer menu is still loading …", and
  Explorer's entries come into the open menu once read – in the file
  list (rows and tiles) and in the folder tree. Tests read no menus of
  the system any more.
- **Marks read and written beside the window:** The badges of the lists
  a file is on no longer read its folder's `.filelist` files while the
  list, the tiles or the preview are drawn: they show what is known, a
  thread reads the rest, and they come in once read. [^] and [1] … [9]
  write the list files on a thread too, one after the other, and say
  when it is done. Fitting the name column counts the badges known.
- **Lists in the search found beside the window:** A search for what
  lists hold (`&1`, a list's chip) finds their files on the search's
  thread – going through the folder searched and reading their
  `.filelist` files –, no longer in the window before the search
  starts.
- **Exclusions worked out beside the window:** Setting exclusions goes
  through the whole index – what they leave out, every folder's totals
  without it, the files on lists among them (`&1`) –; a thread does that
  now, the window shows what it showed until it is done. Meanwhile what
  scans bring waits, so what was worked out still fits. Dragging the
  size slider moves freely: the newest values are worked out once the
  ones before are done. A tree read anew gets the exclusions the same
  way.
- **The lists found after a scan beside the window:** Once all drives
  are read, the file lists in them (for the suggestions of `&1`) are
  looked for on a thread – it goes through the whole tree –, no longer
  in the window as it takes in the last of the scan.
- **The folder tree made beside the window:** Its rows are made anew
  whenever entries come or go – during a scan many times a second. With
  folders unfolded that hold many (2,000 entries together), a thread
  makes the rows below Quick access now – sorting all those folders –,
  one at a time; the tree shows the rows as they were until then. Quick
  access and the places stay at once. The favorites, subst drives and
  folders visited last are looked for in the tree once, no longer each
  time (a big folder on the way was gone through entry by entry); and
  while searching, whether a folder has subfolders with hits is no
  longer worked out each time it is drawn.
- **A file list opened is read beside the window:** Opening a
  `.filelist` reads the lists in its folder on a thread, then shows the
  files on it – no longer in the window, which waited for the disk (or
  the network).
- **Many entries selected no longer slow the list down:** With a whole
  list selected, every selected row drawn put together the paths of all
  of them for dragging – each frame. What a drag takes is put together
  once for each selection now, the paths only once it is dragged.
  The status bar's sizes (all entries, those selected) and the
  selection in list order – asked for each frame and every few tenths
  of a second – are worked out once for each list, selection and state
  of the tree as well, no longer by going through the whole list each
  time.
- **"Rename many" beside the window:** The preview – which looks on disk
  for every new name, whether it is taken – is made on a thread at each
  keystroke; meanwhile it shows the one before. "Apply …" and "Rename
  now" check again and rename on a thread too, as does "Place with a
  number"; the buttons wait meanwhile. While searching, a folder
  selected stands for its matches – those were looked for once for each
  folder selected, now once in all.
- **Undo beside the window:** Ctrl+Z puts back or takes away what was
  done on a thread – a copy of thousands of files went to the Recycle
  Bin in the window –, one undo at a time. Moving back to another drive
  looks on disk for each entry on its thread too, and "Place with a
  number" after an undo moves them there.
- **The clipboard's files counted beside the window:** Files another
  program copied that the index does not know are looked at on disk on
  a thread – perhaps on the network –, no longer in the window each time
  something is copied; meanwhile they are not counted. Those the index
  knows are looked up folder by folder (thousands copied from one big
  folder: it is gone through once, not once for each).
- **Pasting and dropping look on disk beside the window:** Which of the
  entries land where nothing was (for Undo) is looked at on the thread
  that copies or moves them, no longer in the window before it starts –
  each one, perhaps on the network.
- **The question before deleting worked out beside the window:** What
  would go – while searching or with exclusions: only what is shown – is
  gone through on a thread (a big folder holds very many); the question
  comes once that is done.
- **What goes into an archive counted beside the window:** The dialog
  for packing opens at once; the files that go in (without what the
  exclusions leave out) are counted on a thread, and the line saying how
  many shows once they are.
- **The treemap laid out beside the window:** A folder with very many
  below it (20,000 entries) is laid out on a thread – each folder's
  entries sorted, all placed –, one layout at a time; meanwhile the tiles
  as they were. It was laid out in the window whenever the tree changed,
  during a scan many times a second, and at every step of dragging the
  edge of its dock.
- **Many entries after copying or deleting found in one go:** What went
  (deleted, moved away) is looked up in the tree folder by folder, and
  so is what is to be selected after copying – looked for each few tenths
  of a second until it is there. One by one, thousands in a big folder
  went through it once each.
- **After copying, moving, undoing: the disk asked on the thread:**
  Whether what went is gone and what came is there is looked at on the
  thread that did it, no longer in the window afterwards – each entry,
  perhaps on the network. A file left half decrypted is removed there,
  too.
- **What a photo tells: its date looked at beside the window:** When the
  photo shown in full screen was last written – what it tells is kept
  by it – is looked at on a thread; the info shows a moment later.
- **Fitting a column to a long list beside the window:** A double-click
  on the border after a title measures every text of the column; from
  2,000 rows that is done on a thread (with a text system of its own),
  and the column fits once it is.
- **The arrows and Shift in a long list without going through it:** Where
  each entry is in the list is noted when the list is made (for a long
  one on its thread); the arrows, Shift+click, the band and Ctrl+Space
  look it up there instead of searching the whole list at every step.
- **Comparing with the disk: the folders gathered on its thread:** Where
  a drive is not watched whole (USB sticks, Linux), opening a folder
  compares everything below it with the disk, and after changes were
  lost all folders read. Which folders those are is now gathered by the
  thread that compares them, not in the window before it starts – below
  the top of a drive, very many.
- **The drives asked beside the window:** At the start and when all
  drives are read anew (F5 on "This PC"), what drives there are, how big
  and which can be watched is asked on a thread – a network drive that is
  not there can take seconds to answer –, and only once, not twice; the
  scan starts once they answered.
- **System icons fetched beside the window:** The icons by file type and
  the folder icon are fetched on a thread the first time, like the icons
  of single files already were (the shell may load icon handlers);
  meanwhile the symbol shows.
- **"New", renaming in place and Escape beside the window:** Making a new
  folder or file (and finding a free name for it), renaming an entry in
  the list and taking a new one away again with Escape are done on a
  thread – the folder may be on the network. A free name taken meanwhile
  ("New" twice quickly) is passed over for the next one.
- **"Trash" on Linux and macOS:** The question before deleting, its
  buttons, the toolbar, the messages and Undo name the bin as the system
  does – "Recycle Bin" stays on Windows only (Spanish: "Papelera" there,
  "Papelera de reciclaje" on Windows).
- **New folders and files are named in the list, no dialog:** "New" (menu,
  Ctrl+Shift+N, Ctrl+Alt+N) makes the entry at once under a free name and
  edits its name in place, like Explorer – in the row, or in the tile.
  Enter or clicking elsewhere keeps the name; it stays one step for undo.
  Escape takes the new entry away again – unless something was put into
  it meanwhile. "New" for a folder the list does not show (from the folder
  tree) goes there first. F2 in tiles now shows the name field in the tile
  too.
- **The remote panel names in place too:** "New folder" makes the folder
  on the host at once under a free name ("New folder (2)" …) and edits its
  name in the row; Escape takes it away again while it is empty. "Rename"
  there edits in place as well – no dialog for either –, and so does F2,
  like in the Files panel.
- **The remote panel's keys work like the Files panel's:** the arrows,
  Page Up/Down, Home and End move the selection (Shift extends it, Ctrl
  moves only the cursor, Ctrl+Space puts an entry in or out), Enter opens,
  Backspace goes up, Ctrl+A selects all, Del deletes on the host (after
  asking), Escape lets go of the selection or of the search hits, and
  letters jump to a name.
- **The window's keys in a remote panel are meant for the host:** F5 reads
  its folder again, Ctrl+Shift+N makes a folder there, Alt+↑ goes up there;
  Ctrl+Alt+N makes nothing. Until now they acted on the Files panel behind
  it, and Escape in the panel's fields put the Files panel's search aside.

### Fixed

- **Linux and macOS: a drop from another drive copies.** Files dropped on
  a folder from a USB stick, a network share or another disk were moved,
  as if they were on the same drive – there every path starts at `/`,
  and only that was compared. Now the file system each is on decides,
  as in Finder and GNOME Files: another one copies, the same one moves.
  Ctrl still copies, Shift still moves. On Windows nothing changes.
- **The checks pass on Linux, macOS and GitHub's Windows too:** their
  first run failed on all three. On Linux one test watched `/` with
  everything below it – a watch for every folder of the system – and the
  runner gave up; it now only names what it checks. Tests no longer
  assume Windows paths (the archive name's date and counter), wait for
  what runs on threads before changing the disk (a folder opened is
  compared first; photos are read before the order counts), take what
  macOS tells of a rename (something happened in the folder: listed
  again) and accept a folder an administrator may read despite its
  permissions. The workflow now runs every crate's tests
  even after one failed.
- **The sort arrow follows into another folder:** Each folder keeps its
  own sort order, but going from one folder into another left the arrow
  in the list's head where the last folder had it – sorted by size there,
  the new folder seemed sorted by size too while it was sorted by name.
  The head now shows how the folder entered is sorted; so does a list
  opened beside it.
- **Monospace text no longer names a font that may be missing:** The
  search chips, the help on typing, the overview's pictures, the console
  and a new host's fingerprint used Consolas (Menlo on macOS) by name –
  on Linux, where Consolas is rarely installed, gpui stops at a family it
  cannot find. They take the theme's monospace family now, which falls
  back to one that is installed (DejaVu Sans Mono, Noto Sans Mono …).
- **Leaving a name edited in place keeps the focus where it went:**
  Clicking the address bar or the search field while renaming (F2) kept
  the name typed, but sent the keyboard back to the file list.
- **Folders keep opening when Platzwart moves:** Where Platzwart stands in
  for Explorer, folders, drives and Win+E now open through the small helper
  in `%LOCALAPPDATA%\Platzwart`, which stays where it is. It starts
  Platzwart – or Explorer, should the folder Platzwart came in be moved or
  deleted, after an update, say. Until now nothing opened then, and the
  setting even showed itself switched off. Each start of Platzwart puts the
  entries right again: to itself, if the one they named is gone.
- **Drives open with a double-click:** Opened in Platzwart, a drive came as
  `C:"`, and Platzwart opened its usual folder instead.
- **Switching off gives back what was there:** The entries of another file
  manager for folders, drives and Win+E, replaced when switching on, come
  back when switching off; until now they were gone.
- **The Win+E helper never runs as administrator:** Switched on in a window
  opened as administrator, it ran with those rights, and so did everything
  Win+E opened. Now it starts with the next Platzwart without them, or at
  sign-in.
- **OpenDocument files can no longer bring the preview down:** Tables in
  table cells with repeated rows and cells multiplied their text level by
  level – a file of a few KB could fill the memory before the preview's
  limit took effect. The limit now holds while tables are read.
- **"Rename many" with the path, across drives:** Entries on two drives
  have no common folder, and with the path included they were moved into
  the folder Platzwart was started in (`…\Users\…`). Now each path counts
  from its own drive, and the entry stays on it.
- **"Open as administrator" keeps to its own account's settings:** Opened
  with another account's administrator rights, Platzwart went on with the
  settings folder of the account it came from – whose programs added to
  the context menu then ran with those rights. Now it uses the settings of
  the account it runs as; with the same account they are the same as
  before.
- **LocalSend:**
  - Files only go to the device they are meant for: its certificate must be
    the one whose fingerprint it announced. Until then any computer nearby
    could pass itself off as "my phone".
  - What another device sends Platzwart about itself and the files it
    offers is refused beyond 4 MB, unread; until now any device nearby
    could fill the memory without asking.
  - An offer arriving unasked declines with Enter – a press of Enter while
    typing accepted it.
  - The size of the files offered no longer wraps round (and shows "5 B").
  - Files accepted whose sender broke off no longer keep receiving busy
    until Platzwart restarts: after a minute without uploads the next offer
    is asked about.
- **Remote hosts (SSH):**
  - A host that shows a key of another kind than the one on record counts
    as changed, not as new: "Trust" no longer stands between a changed key
    and `~/.ssh/known_hosts`. Platzwart asks for the kind on record first,
    as OpenSSH does, so a host with several keys keeps showing the same.
    An entry for the host that cannot be read lets nothing in.
  - Hosts without SFTP: a line break in a file name could make up entries
    in the list and the search – with "Delete" on such a made-up entry
    removing another folder, `/home` say. Names now come whole, and only
    what lies in the folder is shown.
  - Hosts without SFTP: uploading no longer replaces a file of the same
    name there unasked; it is refused, as over SFTP.
- **No more crashes on:**
  - a file name whose ending holds a Kelvin sign `K` in place of a `K`
    (`Karte.Kmz`), shown or extracted;
  - tar and 7z archives giving a file a time no computer can hold – the
    files come out, without that time;
  - deleting a computer or share of the network that was never opened.
- **Renaming never replaces another file:** F2 from `a.txt` to `A.txt`
  replaced a file `A.txt` where a folder tells case apart (WSL's, or on
  Linux) – now it is refused, as any name taken is.
- **A name cannot carry a drive:** Renamed or created as `c:notiz.txt`,
  the file went to drive C's current folder, somewhere else entirely; with
  `a:b` it became hidden in the file `a`. Names now follow the rules of
  "Rename many": no `:`, nothing else Windows refuses.
- **Undo after a move to another drive:** It failed – a rename cannot
  cross drives – and the step was gone from Undo. Now such entries go back
  the way they came, moved by Windows with its progress. And whatever
  cannot be undone stays in Undo, to try again.
- **Del, Ctrl+X and the like act on the selection:** With the cursor
  moved off the selection with Ctrl+arrows, they hit the entry at the
  cursor – deleting what was not selected. Now they are for what is
  selected, as in Explorer; with nothing selected, for the entry at the
  cursor as before.
- **Search:**
  - `*.tar.gz` as a file type finds `Fotos.tar.gz` – it never found
    anything, only the last part of a name counted.
  - "Whole words only" finds `C#`, `C++` and `.NET`: a word may begin or
    end in something else than a letter.
- **The preview no longer reaches into the network for images:** A
  Markdown or HTML file could name an image on another computer
  (`\\server\bild.png`); just showing the file made Windows sign in there
  with the user's account – handing over the password hash. Images now
  come from this computer, the web, the server the file itself is on, or
  a server a network drive is connected to – never from any other.
- **The console starts the shell it names:** PowerShell 7 and Git Bash
  under `C:\Program Files` started unquoted – a `C:\Program.exe` put there
  would have started in their place.
- **Release builds are locked down:** Only the step that creates the
  release may write to the repository; the build tools of GitHub are
  pinned to their exact version; the dependencies are exactly those in
  `Cargo.lock`.

### Known limitations

- **macOS:** Not yet tried on a Mac. Still missing there: system icons,
  the file clipboard (copying and cutting files to paste them), the
  properties dialog, preview handlers and thumbnails, the Explorer
  context menu and restoring from the Trash.
- **Network:** Folders on the network and on network drives are not
  watched; changes made by others only show up after F5.

## [2026.1208.1251] – 2026-12-08

The first version. Platzwart is a file manager for Windows (and, in parts,
macOS) that knows from the start where the space went: at startup it reads all
drives and shows how big each folder is – in an interface that works like
Explorer, only with a treemap, powerful search, preview, archives, SSH and a
built-in console.

### Disk space at a glance

- **Live scan of all drives:** At startup Platzwart reads all local drives in
  parallel. The folder tree, lists and treemap fill up right away; you can
  work while the rest is still being counted.
- **One index for all windows:** All windows of a Platzwart share one index
  and one scan; another window costs hardly any memory. What one window
  deletes, moves or reads again, all of them see; each window has its own
  exclusions. Platzwart quits with its last window.
- **Started only once:** Another start – Win+E, "Open" on a folder when
  Platzwart replaces Explorer, a double-click on `platzwart.exe` – just opens
  a new window in the running Platzwart (per user and session). With
  administrator rights, Platzwart runs on its own.
- **Compact index:** A file takes 32 bytes plus its name, a folder 36 bytes
  more for what only folders need and for its totals; after the scan the
  index gives back unused space. With names it comes to about 68 bytes per
  entry (1.1 million entries: 75 MB instead of 206 MB before). Symbolic links
  and junctions are recognized but not followed.
- **Sizes everywhere:**
  - Every folder shows its size, its share of the parent folder and the
    number of files.
  - "This PC" shows how full each drive is and recognizes `subst` and alias
    drives. A click selects a drive, a double-click opens it – as with
    folders.
- **Treemap:**
  - Folders are frames with a title bar, files are tiles in the color of
    their extension.
  - A click selects the entry in the list, a double-click zooms in,
    a right-click or ↑ zooms back out.
- **Details panel:** It sums up what is selected: count, total size, newest
  and oldest change, a breakdown by file type and the largest files, which
  you can jump to directly.
- **Always up to date:**
  - What other programs create, delete or rename comes into the index
    wherever it is – also in folders no window shows –, so it can be found
    right away, by a search that is on, too; in the folders shown it appears
    at once. Platzwart reads just the folder where something happened again
    (its own entries): known subfolders keep what is known below them, a
    renamed folder keeps everything below it, new ones are read in full.
    This also works while the scan below is still running, and in folders of
    any size; the selection, open folders in the tree and the history are
    kept, and the windows are not redrawn all the time for what goes on
    somewhere on the drive.
  - On Windows internal disks are watched whole, on macOS all drives. On
    Linux – and on Windows for USB drives and memory cards, so they can
    still be ejected – only the folders shown are watched; a folder you open
    is compared with the disk, with everything below it, and what changed
    meanwhile is read again. Nothing runs in the background until then.
    Should the system lose changes under heavy load, the folders known are
    compared with the disk the same way.
  - F5 reads the folder again; on "This PC", everything.

### Works like Explorer

- **Folder tree:**
  - Quick access with pinned folders; just drag folders into it – also from
    "Recent folders".
  - "Recent folders"; like the other sections it can be collapsed or hidden.
    Its folders can be dragged like any other: into another folder or out of
    the window.
  - As in Explorer's navigation pane, thin lines set the groups apart: Quick
    access, the recent folders, "This PC" with the network, the remote hosts
    with LocalSend. The arrow keys pass over them and over the section
    headings.
  - Drives made with `subst` stand among the drives of "This PC", by their
    letter, as in the list of drives: with their folders, unfolded apart
    from the folder they stand for, and what is opened inside one stays
    below it. Their menu is that of a drive; Del and F2 do nothing there,
    Ctrl+V pastes into the folder.
  - Git repositories appear in a calm turquoise with a branch icon.
  - Sortable by name, size, files, date modified or date created, ascending
    or descending, via the button in the panel bar. While searching, what the
    matches contain is what counts; the choice is kept.
  - Next to each folder is the value it is sorted by: the size (also when
    sorted by name), the number of files or the day it was modified or
    created. The scrollbar does not cover the value.
- **File list:**
  - Columns as in Explorer, plus Share, Files and "Date created".
  - Columns can be moved, shown and hidden, and filtered by value through
    their header.
  - Optionally grouped by date (Today, Yesterday, Last week …).
  - Details or tiles, the sort order and the date groups are remembered for
    each folder, as in Explorer: a folder opens the way it was left, a folder
    without settings of its own shows details sorted by name. A flat list
    starts from its folder's view; what is chosen there stays there.
  - A double-click on the border after a column's title makes the column
    just as wide as its widest entry and its title – also in the rename
    preview and the archive preview.
- **Opening files (Windows):** as Explorer does, with the file's default verb
  and its own folder as the working folder – by double-click, Enter, the
  preview's "Open" button or from an SSH host; so do the commands of
  Explorer's context menu. A batch file (`.cmd`, `.bat`) with relative paths
  finds what lies next to it.
- **Keyboard and mouse as usual:**
  - Arrow keys, Shift for ranges, Ctrl+arrows and Ctrl+Space for scattered
    selection.
  - Rubber-band selection; F2 renames right in the row; Alt+←/→ moves
    through the history.
  - As in Explorer, Ctrl+N opens another window on the folder shown.
  - Typing jumps in the list and the tree to the first entry that starts
    that way; letters typed quickly count as one word, the same letter
    again jumps to the next one.
- **Drag & drop and clipboard:**
  - On the same drive files are moved, otherwise copied; Ctrl or Shift
    forces one or the other.
  - The clipboard uses Explorer's format, so copy and paste work in both
    directions. Ctrl+C/X/V, Del and F2 work in the file list as in the folder
    tree (there for the selected folder).
  - Files that are not on a drive yet – copied on the host of a virtual
    machine or in a remote desktop session, attachments copied in a mail
    program, what is inside a ZIP file copied in Explorer – are pasted as
    Explorer does, with its progress and conflict dialogs; Ctrl+Z takes them
    out again.
  - After a paste or a drop the list stays where it is and what landed is
    selected – just as after a new item, extracting, renaming or undo.
  - If exclusions or a search hide something, Ctrl+C/X and Ctrl+V in
    Platzwart copy or move only what is visible, in the same folder
    structure; the status bar says what is left out. (Pasting in Explorer
    still takes the folders whole.)
  - Files and folders dragged past the window's edge go on with Windows' own
    drag and drop, as from Explorer: drop them in Explorer, on the desktop or
    in any program, with copy, move or link as the keys held and the target
    decide. Results of a search from several folders go together.
  - The box of a drag sits right below the pointer. [Esc] calls the drag off:
    files, folders and panels go back where they came from, and letting go
    then drops nothing.
  - A field in the command bar shows what is on the clipboard: files with
    count and size, also those not on a drive yet (with a note when only
    what is visible goes along), or other content with MIME type and size. A click unfolds a card, as with
    the search: all formats as a table (Format, MIME type, Size) and the
    selected one as a view (HTML, picture, file list) or as source or hex
    dump.
- **Context menu in Windows 11 style:**
  - A toolbar at the top (Cut, Copy, Paste, Rename, Delete).
  - Below "Open" come "Copy as path", archiving and extracting, then the
    entries of Explorer and of installed programs (7-Zip, Git,
    Notepad++ …).
  - Plus "Open with", "Copy as path", "New" (folder, text, Markdown, JSON,
    empty file) and "Properties".
  - Customizable by right-clicking an entry: hide it (Platzwart's own as well
    as Explorer's, if wanted with its whole submenu), add a program that
    opens the selection, or show hidden entries again. This also works on
    entries that open a submenu themselves ("New", "Include in library" …).
- **Tiles:** Files appear as tiles with thumbnails from the Windows cache.
  Their size can be set smoothly up to the full panel width (also with
  Ctrl+mouse wheel) and applies to all lists; visible tiles load first.
- **Locked folders:** Platzwart offers "Open as administrator". With
  administrator rights it also reads folders that are closed even to
  administrators (System Volume Information, other users' folders) – through
  Windows' backup privilege, read-only. For this Platzwart restarts and
  carries on where it was: the search (field, terms, chips, options),
  exclusions on or off, flat view, the file lists with their folder, sort
  order and pinning, Back and Forward and the window position all come
  along; the settings are the same. The old window closes only once the new
  one is open – if it does not start, the old one stays and says so. Other
  windows stay open.
- **Instead of Explorer (optional):** Platzwart opens folders (and on older
  Windows versions Win+E too). This applies only to the current user, needs
  no admin rights and can be switched off again. Win+E has a checkbox of its
  own (see below): with that one alone, Win+E opens Platzwart, while
  a double-click on a folder in Explorer stays in Explorer. "Show in
  Explorer" always opens Explorer.
- **Win+E through a small helper (optional):** Newer Windows 11 versions
  (from late 2026) start Explorer directly on Win+E and no longer consult the
  registry entry. So Platzwart takes the key away from Explorer
  (`DisabledHotkeys`, takes effect after the next sign-in), and a small
  helper starts at sign-in: `platzwart-win-e.exe` (about 200 KB, under 1 MB
  of memory), with no window and only Win+E as an ordinary keyboard
  shortcut – no keyboard hook, it sees no other keys. On Win+E it starts
  `platzwart.exe`, which opens a window in the running Platzwart; if the exe
  is gone, it opens Explorer. The helper is embedded in `platzwart.exe` and
  unpacked to `%LOCALAPPDATA%\Platzwart` – so it never locks
  `platzwart.exe`, and updating stays possible: replace the exe (windows
  closed), start Platzwart; it unpacks and starts a newer helper by itself.
  Switching it off removes the helper, the autostart and the key block;
  other disabled keys stay.

### Search and filter

- **Name search instantly in the index, content search in the background:**
  - several terms, regular expressions, match case, whole words;
  - contents that were read stay in memory, compressed (zstd), so the next
    search does not read the disk again; the size of this cache can be
    set.
- **Chips narrow the search**, independently of the search text:
  - `*.pdf` for extensions, `Projects/` for folders;
  - `@code`, `@img` … for type groups; search groups of your own can be saved
    and managed;
  - `&1` for file lists (see Marks);
  - while you type, a list suggests matching chips.
- **Exclusions:** The same chips plus a size range hide files and folders
  everywhere, even without a search: in the tree, lists, treemap, Details and
  when archiving. They apply per window: the index only remembers what the
  window hides, and its totals (about 2.6 MB for 1.1 million entries); it
  still keeps hidden files up to date.
- **Pasting lists:** Pasted text is split at every whitespace (space, tab,
  line break): in the search terms each part becomes a term or chip, in the
  exclusions a chip (there `,` and `;` separate too). What is in quotes stays
  together (`"Program Files/"`). A list over several lines in the search line
  opens the search terms; words separated only by spaces stay a single search
  text there.
- **Only the matches count:** During a search the tree, lists, treemap and
  Details show only what was found, with the matching sizes. The preview
  pages through matches only.
- **Esc turns everything off:** Search, chips, exclusions and a list from the
  Details panel are gone with one press; Esc again brings them back, the
  search in the same folder.

### Preview

- **Text and source code:** with syntax highlighting for about 200 languages.
  Files are read up to a size that can be set (100 MB at first); it also
  applies to the clipboard card.
- **Markdown, HTML and SVG:** rendered, or as source at the push of a button.
- **JSON and XML** (also JSONC, JSON Lines, MusicXML, csproj …) appear
  formatted – one entry or element per line, indented – or in the original
  at the push of a button. Even truncated or not quite valid files can be
  read this way.
- **Pictures** fit the panel; when you page through, the preview loads the
  next ones in advance.
- **Archives** show their contents in a table like the file list: name,
  folder, type and size in columns of their own; a click on a title sorts,
  the borders drag and fit as there, and the widths stay for the next archive.
- **Documents:**
  - PDF, Office and Outlook go through the Windows preview handlers.
  - Platzwart also shows Word, Excel, PowerPoint and OpenDocument as text
    without Office installed.
- **Full screen for pictures:**
  - Open with Space, a double-click or the icon; in the preview and Details
    also with F. Borderless on black.
  - Arrow keys, Space or the mouse wheel page through.
  - Holding the mouse button shows 100 %, moving the mouse pans the view.
  - Photo data with I or at the right edge of the picture; F or Esc ends.

### Photos and marks

- **Photo data (EXIF):** from JPEG, TIFF and raw, HEIF, PNG and WebP.
  - Columns for date taken, camera and dimensions.
  - Sorting by date taken as soon as a folder contains photos.
- **Marks:**
  - [^] and [1] … [9] put files on lists or take them off again.
  - Each list is a small `.filelist` file in the same folder; lists written
    by hand count too.
  - Marked files carry colored badges in the list, the tiles and the preview.
  - `&1` searches for these files or excludes them; an opened `.filelist`
    shows its files.

### Editing files

- **Rename many:**
  - by replace, template or regular expression, on names or whole paths;
  - with a preview, conflicts included, before anything at all changes on
    disk;
  - when replacing, a small button to the left of the search field takes the
    shared beginning of all names into both fields, and the cursor then sits
    at the end of the new one;
  - the preview table behaves like the file list: column borders can be
    dragged (the width is kept), a click on a column header sorts, a second
    one reverses, a third goes back to the original order – which is also
    what [#] numbers by.
- **Undo (Ctrl+Z):** Renaming, moving, copying, creating new items and moving
  to the Recycle Bin can be undone. What has landed in the Recycle Bin comes
  back from there.
- **Deleting with confirmation:**
  - Before deleting, Platzwart says what goes, how many files are in it and
    how big it is.
  - Del moves to the Recycle Bin, Shift+Del deletes for good. The Recycle Bin
    prompt also offers "Delete for good" on the left.
  - The highlighted button is the one Enter triggers – at first the main
    action; ← and → (or Tab) highlight another one, Esc cancels. When
    "Delete for good" is highlighted, the note "Ctrl+Z brings it back" is
    struck through.
  - Only what is visible right now goes: whatever exclusions or a search
    hide stays, along with its folders, and the prompt says so.

### Archives and encryption

- **Packing:**
  - as ZIP, 7z, tar.gz or tar.zst, with progress and cancel;
  - the main window's filters apply to the archive too;
  - three buttons right of the "Destination file" label put today's date
    (2026-12-05), the time (1523 for 15:23) or the next free number into the
    name – where the caret is in it, otherwise before the extension, set off
    with "-". The counter looks into the destination folder: next to
    `Projekt-1.zip` and `Projekt-3.7z.gpg` it takes 4. Ctrl+Z takes it out
    again.
- **Extracting:**
  - "Extract here" or "Extract to …", also for ZIP containers such as docx,
    epub, jar or apk;
  - safe: nothing lands outside the target folder, nothing is overwritten,
    cancelling cleans up.
- **Encrypting with GnuPG:**
  - with a password or for keys; decrypting works the same way;
  - key management for creating, importing, exporting and deleting;
  - Platzwart uses the installed `gpg` (Gpg4win, Git for Windows,
    Homebrew); it asks for passwords itself.

### Network

- **Network as in Explorer (Windows):**
  - A "Network" section of its own in the folder tree and an entry in
    "This PC" show the computers on the local network. A computer shows its
    shared folders, but not hidden shares such as `C$`.
  - Shares open like folders, also through a path like
    `\\server\share\folder` in the address bar. Platzwart follows it step by
    step and says what cannot be reached and why.
  - No index: on the network each folder is read only when it is opened, and
    only one level deep. F5 looks for computers and shares again.
  - Everything that asks the network runs in the background; the window
    never waits for it.
- **Network drives:** Connected network drives are listed in "This PC" with
  their target, such as `(Z:) Data (\\NAS)`, and can be opened. They are not
  scanned at startup but when first opened – and then in full. On macOS the
  same goes for mounted SMB, AFP, NFS and WebDAV volumes.
- **Remote hosts over SSH:**
  - SFTP, or SCP for hosts without SFTP;
  - profiles can be taken over from `~/.ssh/config`; Platzwart asks about
    the host key and stores no passwords;
  - upload by drag & drop, download, rename, delete;
  - folder sizes and search run directly on the host, without copying
    anything.
- **LocalSend (protocol v2):**
  - find devices nearby, send them files and receive files from them;
  - it only starts when you ask for it; received files land in "Downloads";
  - one for all windows: each shows the same devices. An incoming offer asks
    only the window that was last in front; how a send turned out is shown
    in the window it was sent from.

### Console

- **Built-in console with tabs:**
  - on Windows: PowerShell, PowerShell 7, Command Prompt and Git Bash;
  - elsewhere the login shell, zsh, bash or fish.
- **Select, copy and paste** as in the Windows console.
- **Tab completes** commands and paths in the shell, Shift+Tab goes back.
- **Tabs as panels of their own:** A click detaches the tab shown as a panel,
  and the shell keeps running; it can be moved like any panel.
- **"Open in console"** or in a terminal window of its own.

### Interface

- **Dockable panels:**
  - Folders, any number of file lists, Treemap, Details, Preview, Console,
    Remote hosts and "Rename many";
  - they can be moved by the grip, the title or the gray bar;
  - layout and sizes are kept across restarts;
  - when the last panel of a dock is closed (the console, say), the dock
    collapses completely without leaving an empty strip;
  - when the command bar runs out of room, the buttons for Treemap, Details,
    Preview and Console disappear – the panels stay within reach through
    "View"; with enough room the buttons come back.
- **Appearance:** Light, Dark or the same as the system. Zoom with Ctrl+mouse
  wheel, touchpad pinch or slider; separator lines as you like.
- **Seven languages:** German, English, French, Italian, Dutch, Polish and
  Spanish. The language follows the system and can be chosen in the
  settings.
- **What Platzwart can do:** On first start an overview shows thirteen
  features as tiles – title, a cropped snippet, two bullet points. Platzwart
  draws the snippets itself, so they follow the language, light/dark and
  zoom. A click on a tile puts all tiles in a scrollable column (where they
  can be chosen too) and shows next to it how the feature is used: one
  sentence on what it is about, a drawn screenshot of the feature and
  numbered steps in which keys and buttons are highlighted. The X or `Esc`
  leads back to the tiles, `Esc` there closes the overview.
  Later it opens from the bottom of the settings; in a small window fewer
  tiles sit side by side, and it scrolls.
- **Dialogs:** In every dialog exactly one button is filled – the one Enter
  triggers. At first that is the main action, even while you type in a text
  field (rename, new, password …); ← and → or Tab highlight another button,
  Space triggers it as well, Esc closes. Enter in the editors for search
  groups and remote hosts saves instead of discarding the changes.
- **Crash report:** If a program error ends Platzwart, its message can be
  found afterwards in `absturz.txt` in the settings folder (on Windows
  `%APPDATA%\Platzwart`).
- **Third-party notices:** The packages include `THIRD-PARTY-NOTICES.txt`:
  every open source crate Platzwart is built with, its license, where its
  source is, and its license texts.

### Known limitations

- **macOS:**
  - Still missing: system icons, the file clipboard, the properties dialog,
    preview handlers and thumbnails.
  - The Explorer context menu, restoring from the Trash and dragging files
    out of the window are missing there too.
- **Network:** Folders on the network and on network drives are not
  watched; changes made by others only show up after F5. Platzwart does not
  ask for a user name and password yet: it uses the credentials stored in
  Windows.
