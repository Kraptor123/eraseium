# Eraseium

[![Build](https://github.com/Kraptor123/eraseium/actions/workflows/build.yml/badge.svg)](https://github.com/Kraptor123/eraseium/actions/workflows/build.yml)
[![License: GPL v3](https://img.shields.io/badge/license-GPLv3-blue.svg)](LICENSE)

Eraseium is a free, open-source file shredder for Windows. It overwrites files, folders, free disk space or entire drives before deleting them, so undelete and file-carving tools have nothing left to recover.

It ships as a drag-and-drop desktop app and a command-line tool, both written in Rust.

## Does it actually work?

Each erasure method was tested the same way: put a 436 KB JPEG on a fresh NTFS virtual disk, delete or shred it, then try to get it back three different ways.

| | Undelete from the MFT | JPEG carving | Sectors of the photo still on disk |
|---|---|---|---|
| Normal delete | exact copy recovered | exact copy recovered | 872 of 872 |
| Eraseium, every one of the 23 methods | nothing | nothing | 0 of 872 |

On a real NTFS drive the result was the same: right after shredding a 1.4 MB photo with NIST, Random, Gutmann or Eraseium Special, the clusters it had occupied held none of its 2,735 sectors. A normal delete left all of them in place.

You can repeat these tests yourself with `tools\recovery-test.ps1` (uses a throwaway virtual disk) and `tools\folder-test.ps1` (uses a folder you choose). Both need an administrator terminal.

## What it does

- Shreds files and whole folders, many files in parallel.
- Offers 23 erasure methods, including NIST SP 800-88, DoD 5220.22-M (3 and 7 pass), Gutmann, Schneier, BSI, HMG IS5 and NATO. Methods with verification read the last pass back straight from the disk, not from the Windows file cache.
- Overwrites NTFS alternate data streams too, such as the `Zone.Identifier` stream that stores where a download came from.
- Renames the file to random letters before deleting it, so the original name does not stay in the file table.
- Removes the matching shortcut from Explorer's Recent list and can clear the thumbnail cache.
- Wipes free space on a drive, then asks the SSD to TRIM it.
- Empties the Recycle Bin on every drive.
- Wipes an entire disk and verifies it. The disk that holds Windows is always refused.
- Writes a JSON report of what was shredded and what failed.
- Adds "Shred with Eraseium" to the Explorer right-click menu.
- Can stop at any time, keeps the PC awake during long jobs and can shut it down when done.

Some things are refused on purpose: drive roots, the Windows folder, Program Files, ProgramData, your profile folder, and files with several hard links (overwriting one of those would destroy the data behind its other names too).

## Install

Download the setup file from the [Releases](https://github.com/Kraptor123/eraseium/releases) page. It installs for your user only, so no administrator rights are needed, and it can add the right-click entry.

The newest build of every change is the "latest" pre-release on the same page. It passed the tests, but it is not a finished release.

Or build it yourself, see below.

## Using it

**Desktop app:** drag files or folders onto the window, pick a method, tick the confirmation box and press Shred. You can also right-click any file or folder in Explorer and choose "Shred with Eraseium".

**Command line:**

```powershell
eraseium secret.docx                       # shred one file with NIST (the default)
eraseium "D:\Old photos" -m dod            # shred a folder with DoD 5220.22-M
eraseium --list-methods                    # all methods and when to use them
eraseium report.pdf --report done.json     # also write a JSON report
eraseium --recycle-bin -y                  # empty every Recycle Bin, no prompt
eraseium --wipe-free D:\                   # wipe free space on D: (admin for TRIM)
eraseium --list-drives                     # show physical disks
eraseium --wipe-drive 2                    # wipe disk 2 completely (admin)
eraseium --dry-run C:\temp\stuff           # show what would happen
```

Before anything is destroyed the command line lists every target and asks you to type `YES`. Wiping a whole disk always asks you to type `WIPE DISK n`, even with `-y`. Ctrl-C stops between chunks; files already finished stay shredded.

To run it on a schedule, use Task Scheduler:

```powershell
schtasks /create /tn "Empty Recycle Bin" /sc weekly /tr "C:\path\to\eraseium.exe --recycle-bin -y"
```

## Which method should I use?

NIST SP 800-88, the default, is enough for almost everything: one pass of random data, then a read-back check. Current guidance from NIST is that a single overwrite is enough on modern drives.

The multi-pass methods are there because company or government policies sometimes name them. On today's drives they do not make the data any harder to recover; they only take longer. Gutmann's 35 passes were designed for 1990s disk encodings.

The full list with pass patterns is in [METHODS.md](METHODS.md).

## SSDs and USB sticks

Overwriting a file on an SSD, NVMe drive or flash stick is best effort. These drives move data around internally (wear leveling) and keep spare blocks the operating system cannot reach, so an old copy can survive an overwrite. Eraseium tells the drive to TRIM freed space after a free-space wipe, which helps, but cannot guarantee it.

For an SSD that leaves your hands, the reliable options are full-disk encryption (for example BitLocker) from the start and then destroying the key, or the drive maker's secure-erase tool. Eraseium does not implement NVMe Sanitize or ATA Secure Erase.

## Limits

- NTFS keeps file names in its journal (`$LogFile`, `$UsnJrnl`) for a while; Eraseium does not clean those. Jump Lists, shadow copies and File History are not cleaned either.
- Compressed, sparse or encrypted NTFS files may not be overwritten in place, and the unused tail of a file's last cluster is not wiped.
- `--wipe-drive` has only been tested on files standing in for disks, not on real hardware. Try it on an empty USB stick first.
- Reports are not signed.

## Building

You need Rust (stable) on Windows.

```powershell
cargo build --release                  # command line: target\release\eraseium.exe
cargo build --release --features gui   # adds the desktop app: target\release\eraseium-gui.exe
cargo test
```

To build the installer, install [Inno Setup 6](https://jrsoftware.org/isinfo.php), build with `--features gui`, then run:

```powershell
& "C:\Program Files (x86)\Inno Setup 6\ISCC.exe" installer\eraseium.iss
```

The icon files in `assets\` are generated by `python tools\make_icon.py`.

## License

Eraseium is free software under the [GNU General Public License v3.0 or later](LICENSE).
