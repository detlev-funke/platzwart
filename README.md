<p align="center">
  <img src="assets/platzwart-256.png" width="96" alt="Platzwart">
</p>

<h1 align="center">Platzwart</h1>

<p align="center">
  A file manager for Windows, macOS and Linux that knows where your disk space went –<br>
  Explorer-style, with folder sizes, treemap, search, previews, archives, SSH and a console.
</p>

<p align="center">
  <a href="../../releases/latest"><b>Download</b></a> ·
  <a href="CHANGELOG.md">Changelog</a> ·
  <a href="#building">Build it yourself</a>
</p>

![Platzwart: folder tree with sizes, every file below a folder sorted by size, details and treemap](docs/screenshots/explorer.png)

Platzwart scans all local drives at startup and shows how big every folder is.
It works like Explorer – folder tree, address bar, context menu, drag and drop,
clipboard – except that sizes, shares and file counts are right there everywhere,
and a treemap shows what is eating the space.
Written in Rust with [GPUI](https://gpui.rs) via [GPUI Kit](https://gpui-kit.com).

## Features

- **Disk space at a glance:** live scan of all drives; tree, lists and treemap
  grow as it goes, and changes made elsewhere show up by themselves. Size, share
  and file count per folder, details by file type, the largest files in one click.
- **Like Explorer:** Quick access, recent folders, a context menu
  with Explorer's own entries, drag and drop, cut/copy/paste, undo with Ctrl+Z,
  recycle bin with confirmation. Optionally Platzwart opens folders and Win+E
  instead of Explorer.
- **Search:** in names or contents, with chips (`*.pdf`, `folder/`, `@code`, `&1`)
  and exclusions that apply everywhere; while searching, sizes and treemap count
  only the matches.
- **Views:** details with sortable, movable columns or large tiles with
  thumbnails, groups by date (each remembered per folder), a flat list of all
  files below a folder, several file lists side by side, dockable panels,
  light/dark theme, zoom.
- **Preview:** text and source code with syntax highlighting, images (also full
  screen), documents through the Windows preview handlers or macOS's Quick Look,
  contents of archives.
- **Photos:** date taken, camera and dimensions (EXIF) as columns, marks with
  [^] [1] … [9].
- **Rename many:** replace, template or regular expression, with a preview
  including conflicts before anything changes on disk.
- **Archives and encryption:** pack and extract ZIP, 7z, tar.gz and tar.zst;
  encrypt with GnuPG.
- **Network:** SSH hosts (SFTP/SCP) with search on the host, LocalSend to nearby
  devices, a built-in console.
- **Seven languages:** English, Dutch, French, German, Italian, Polish, Spanish.

The [changelog](CHANGELOG.md) has the full description.

<table>
  <tr>
    <td><img src="docs/screenshots/tiles.png" alt="Tiles view with thumbnails, photo preview and the folder's treemap"></td>
    <td><img src="docs/screenshots/search.png" alt="Search for *.jpg with exclusions: matches as a flat list, sizes and treemap count only them"></td>
  </tr>
  <tr>
    <td align="center">Tiles with thumbnails, preview and treemap</td>
    <td align="center">Search: sizes and treemap count only the matches</td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/dark.png" alt="Dark theme: source preview with syntax highlighting and a console in the folder"></td>
    <td><img src="docs/screenshots/rename.png" alt="Rename many: replace text with a preview of the new names"></td>
  </tr>
  <tr>
    <td align="center">Dark theme: source preview and a console in the folder</td>
    <td align="center">Rename many: a preview before anything changes on disk</td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/menu.png" alt="Context menu with Explorer's own entries"></td>
    <td><img src="docs/screenshots/archive.png" alt="Compress to archive dialog: format, compression, destination, encryption"></td>
  </tr>
  <tr>
    <td align="center">Context menu with Explorer's own entries</td>
    <td align="center">Compress to ZIP, 7z, tar.gz or tar.zst, optionally encrypted</td>
  </tr>
</table>

## Installing

Ready-made packages are on the [releases page](../../releases/latest):

- **Windows (x64):** unpack `Platzwart-<version>-windows-x64.zip` and run
  `platzwart.exe` – no installation needed. The file is not signed, so Windows
  SmartScreen asks on first start ("More info" › "Run anyway").
- **macOS (Apple Silicon and Intel):** open `Platzwart-<version>-macos-universal.dmg`
  and drag Platzwart to "Applications". The app is not notarized; start it the
  first time with right-click › "Open" in the Finder.
- **Linux (x64):** on Debian and Ubuntu install
  `Platzwart-<version>-linux-x64.deb` with `sudo apt install ./Platzwart-<version>-linux-x64.deb`.
  Elsewhere unpack `Platzwart-<version>-linux-x64.tar.gz` and start
  `./platzwart`; `./install.sh` adds it to the application menu (for you in
  `~/.local`, or `sudo ./install.sh /usr/local` for everyone). Both need
  glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36 and later), X11 or
  Wayland, and a Vulkan or OpenGL ES driver.

Every package comes with a `.sha256` file holding its checksum.

Platzwart offers newer releases itself: when the settings menu (the gear) opens,
it asks GitHub, and a newer release shows at the bottom of the menu. "Install"
downloads it, checks it against its checksum and puts it in place; "Restart now"
starts it. An installation from the `.deb` gets the package downloaded and opened
with the system's software installer; one in a folder Platzwart may not write to
(Program Files, `/usr/local`) shows the release page instead. The check can be
turned off there.

## Building

Requirements:

- Rust as pinned in `rust-toolchain.toml` (rustup installs it automatically)
- Windows: Visual Studio 2022 with "Desktop development with C++", CMake on the
  `PATH` (Visual Studio ships one in `Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin`)
- macOS: Xcode Command Line Tools
- Linux: a C compiler, pkg-config and the development files of fontconfig,
  FreeType, Wayland, xcb and xkbcommon – on Debian and Ubuntu
  `sudo apt install build-essential pkg-config libfontconfig-dev libfreetype-dev libwayland-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev`
  (and `dpkg-dev` for the package)

```sh
cargo run -p platzwart        # the app
cargo test --workspace        # tests
cargo run --release --manifest-path tools/make-icon/Cargo.toml   # re-render the icon
cargo run --manifest-path tools/notices/Cargo.toml   # update THIRD-PARTY-NOTICES.txt
```

[`.github/workflows/ci.yml`](.github/workflows/ci.yml) runs clippy and the
tests on Windows, Linux and macOS for every push to `main` and every pull
request.

## Versions and releases

A version is named by the date and time it is made, as `YYYY.MMDD.HHMM`
without leading zeros: `2026.1205.1523` is 5 December 2026, 15:23, and
5 January, 9:30 is `2026.105.930`. It is set once for all crates in the
workspace `Cargo.toml` (`[workspace.package] version`). Platzwart shows it at
the bottom of the settings, Windows in the file properties of `platzwart.exe`.
A new version gets an entry at the top of the changelog, `## [<version>] –
<date>` – a test checks that version, date and changelog match.

A release is made from a tag:

```sh
git tag v2026.1205.1523
git push origin v2026.1205.1523
```

The workflow [`.github/workflows/release.yml`](.github/workflows/release.yml) then
builds the Windows package, the macOS universal disk image and the Linux
archive and Debian package, and creates a **draft release** whose notes come from the version's changelog entry. Review the
draft and publish it on GitHub. The packages can also be built locally:

```sh
pwsh packaging/windows/package.ps1    # Windows → dist/Platzwart-<version>-windows-x64.zip
bash packaging/macos/package.sh       # macOS   → dist/Platzwart-<version>-macos-universal.dmg
bash packaging/linux/package.sh       # Linux   → dist/Platzwart-<version>-linux-x64.tar.gz and .deb
```

## Layout

```
crates/core      platzwart-core: everything without UI (modules: see its lib.rs)
crates/archive   platzwart-archive: archives (ZIP/7z/tar.gz/tar.zst), Office text, GPG
crates/shell     platzwart-shell: desktop integration (Windows shell, freedesktop.org on Linux)
crates/remote    platzwart-remote: SSH hosts (SFTP, SCP, search on the host)
crates/localsend platzwart-localsend: LocalSend protocol v2
crates/names     platzwart-names: names from elsewhere made safe as local file names
crates/win-e     platzwart-win-e: small helper for Win+E (embedded in platzwart.exe)
crates/gui       platzwart: the user interface
tools/make-icon  renders assets/platzwart.svg to .ico/.png
packaging        packaging for Windows, macOS and Linux
```

## Not done yet

- macOS: not yet tried on a Mac (only built and checked); the context menu
  has no "Share" and no tags, and no Quick Actions but workflows (not the
  Finder's own or those of app extensions); the Finder's Cmd+V copies what
  was cut in Platzwart (its ⌥⌘V moves it); without the permission to
  control the Finder, trashed items have no "Put Back" there and undo needs
  macOS to let Platzwart into the Trash
- Linux: PDFs and videos preview as one picture (the first page, a frame),
  not page by page or played; under Wayland a window opened for a later start
  can come up without focus (gpui takes no activation token for a window of
  a running app); without XWayland the file clipboard reaches other
  programs only where the compositor has data control (KDE Plasma, the
  wlroots desktops – GNOME starts XWayland when asked)

## License

Platzwart is licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option.

The open source crates it is built with, their licenses and license texts are
listed in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt), which every
package includes. `tools/notices` writes it from `Cargo.lock`; the packaging
scripts run it, so a package always lists the crates it was built with.
