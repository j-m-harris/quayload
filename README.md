# QuayLoad

Sync folders to an Android phone over USB, copy files off it, and see what is using its space. It runs on Linux and
Windows, and suits music, books, documents or anything else you keep on both.

[See what it can do](https://j-m-harris.github.io/quayload/), or take a quick look here.

**Sync:** compare a folder with the phone, check the changes, then send only what's different.

![Comparing two folders, approving the changes and sending the songs](docs/images/sync.webp)

**Browse:** look through the phone and copy files or whole folders to the computer.

![Opening the camera folder, selecting photos and copying them](docs/images/browse.webp)

**Space:** see which files and folders are filling the phone.

![Opening a folder on the map and finding the largest video](docs/images/space.webp)

**SD cards:** if the phone has one, use it beside the phone's own storage in all three.

![The phone's own storage and its SD card on one map](docs/images/card-space.png)

## Summary

QuayLoad is a desktop app for Linux and Windows, written in Rust. It compares a folder on the computer with one on the
phone, shows the differences, then transfers only those. It can also browse the phone, copy files and folders to the
computer, delete files, and map what is using space. It doesn't need USB debugging or an app on the phone.

It uses [`mtp-rs`](https://crates.io/crates/mtp-rs) for the MTP protocol and [`gpui`](https://crates.io/crates/gpui)
with [`gpui-component`](https://crates.io/crates/gpui-component) for the interface.

## Install

### Linux

Download the AppImage from the [latest release](https://github.com/j-m-harris/quayload/releases/latest), make it
executable and run it. It needs 64-bit x86 Linux with glibc 2.39 or newer, such as Ubuntu 24.04, and a Vulkan driver.
It has been tested with a Google Pixel, a Redmi Note 11 and a Samsung Galaxy A23.

If the app can't open the phone, close any file manager that is showing it. Some systems also need the `libmtp` package,
whose device rules let users open phones.

To build it, install Rust 1.100 with rustup, then run `./install-app.sh`. That adds the app to the desktop menu for the
current user. Run it again to update that copy, or with `--uninstall` to remove it.

### Windows

Download the Windows zip from the [latest release](https://github.com/j-m-harris/quayload/releases/latest), extract it
and run `QuayLoad.exe`. It needs 64-bit x86 Windows 10 or 11. It uses Windows' own phone driver and needs nothing else
installed. To remove it, delete the folder. Its settings and sync history are in `%APPDATA%\quayload` and
`%LOCALAPPDATA%\quayload`. It has been tested with a Google Pixel.

The program isn't signed, so Windows may say that it protected your PC. Choose More info, then Run anyway.

With some phones, Windows can take several minutes to answer after files change. The app waits for it. Windows also
doesn't allow some names that phones do, such as those with a `?` or `:`. Those files are listed as not copied.

To build it, install Rust 1.100 with rustup, Python and the Visual Studio C++ build tools, then run
`packaging/windows.sh` in Git Bash. The zip goes in `dist`.

### Check a download

From version 0.2.0, GitHub signs a record of how each file was built. With the [GitHub CLI](https://cli.github.com),
this checks that a file came from this repository's source:

```sh
gh attestation verify <file> --repo j-m-harris/quayload
```

## Usage

Connect and unlock the phone, then set its USB mode to "File transfer".

### Window

Compare shows what a sync would do and changes nothing. It also estimates how long the sync would take. Sync asks for
confirmation before it starts. While working, the window shows each stage, the time left, the speed, the current file
and every finished action. Stop ends either one. The folders are remembered for next time.

About, at the top right, shows the version and the commit it was built from. It links to the home page, the source and
the form for reporting a problem, with the version filled in.

If the phone is unplugged, the app says what had finished and waits for it to come back. A sync then compares again and
shows what is left to approve. Downloads, folder lists and scans carry on by themselves. A deletion never does.

The Browse phone tab lists the phone's files, beside a tree of its folders. In the tree, the arrow expands a folder
and the name opens it. In the list, double-click opens a folder. Right-click either for a menu. Select files or
folders, choose where to copy them and press Download. Folders are copied whole, including hidden files, with their
dates. Files already on the computer are never overwritten: identical ones are skipped, and different ones are listed
as not copied. Downloading again after a stop fetches the rest. Folders already opened show at once, while the app
checks the phone for changes.

If the phone has an SD card, the top of the Browse phone tab lists both storages, and the Space tab maps both. A sync
goes to the phone's own storage. After the first Compare, the Sync tab offers the card as well. Windows doesn't say which
storage is the card, so there the first Compare asks you to choose.

Delete selected asks one question, in a dialog, if only files are selected. If the selection has a folder in it, a
report lists what would go and what would stay. Empty this folder gives the same report. It covers every file in the
folder on show, and leaves subfolders and hidden files unless told otherwise. By default, a report only offers files
with a copy on the computer of the same name, size and date. Contents aren't compared. "Check for a copy" gives the
report for chosen files too. Deleting can't be undone.

The Space tab reads every folder and draws a map in which each file's area is its size, coloured by type. The list
beside it has the same figures, and a bar above shows how much of the whole phone is free. Select something in the map
or list to find it in the other, and click a type to make its files stand out. Double-click a folder to zoom in.
Double-click a file, or right-click anything, to show it in the Browse tab, where it can be downloaded or deleted. The
Show in Browse button above the map does the same for the selection, or for the folder on show if nothing is selected.
Back to Space then returns to the same place on the map.
Phones don't show installed apps, their private data or Android itself over USB. The map puts them in one grey block,
sized from the phone's own total.

### Command line

Report what a sync would do, without changing anything:

```sh
cargo run --release --bin mtp-sync -- ~/Music Music --trust-size
```

Options:

- `--apply` carries out the sync. It asks for confirmation before overwriting or deleting files.
- `--trust-size` accepts phone files whose size matches but whose date doesn't. Use it for the first sync of a library
  that another tool copied.
- `--delete` deletes files that exist only on the phone.
- `--skip nfo,sfv,sh` leaves out files with those extensions, and the report lists them.
- `--storage "SD card"` syncs to that storage. Without it, a sync goes to the phone's own storage.
- `--full` lists every action.

Ctrl-C stops a sync. Running it again picks up what is left.

## Development

```sh
./run-app.sh ~/Music Music                                    # builds and runs the app
TZ=UTC cargo test --features quayload_sync/virtual-device     # the sync engine, on a simulated phone
./test-app.sh                                                 # drives the window, on a simulated phone
```

The simulated phone's clock is in UTC. GitHub Actions runs both sets of tests on every push, with a virtual display for
the window. `packaging/appimage.sh` builds the AppImage, and `packaging/windows.sh` the Windows zip. The scripts above are
for Linux. On Windows, run cargo directly:

```sh
cargo run --release -p quayload
cargo test --features quayload_sync/virtual-device
cargo test -p quayload --features testing
```

The simulated phone's dates only match on Windows while the computer's clock is set to UTC or the same time.

Try the window with a folder standing in for the phone. The folder needs a `Music` folder inside it:

```sh
FEATURES=testing ./run-app.sh --virtual /tmp/fake-phone /path/to/music Music
```

If `/tmp/fake-phone.sd` exists too, it's the phone's SD card.

## Licence

Copyright (C) 2026 j-m-harris

QuayLoad is free software: you can redistribute it and modify it under the terms of the
[GNU General Public License](LICENSE), version 3 or any later version. It comes with no warranty.
