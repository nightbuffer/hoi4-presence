# hoi4-presence

Shows what you're doing in Hearts of Iron IV on your Discord profile: country, flag, ideology, date and difficulty, with an ironman badge on ironman saves. No mod, so checksum and achievements aren't affected.

<img src=".github/card.png" width="285" alt="Discord card while playing">

It's a single file under 1 MB with nothing to install alongside it. While the game is closed it sits at about 150 KB of RAM and 0% CPU until HOI4 starts.

In menus it shows "In the main menu", "Starting a new campaign" or the loading percentage. Each line can be turned off.

## Install

Get `hoi4-presence.exe` or the Linux tarball from [releases](../../releases) and run it. There's no installer.

First run asks if it should start when you log in. After that it sits in the tray; click the icon for the options.

The exe isn't signed, so Windows may show "Windows protected your PC". Click More info, then Run anyway. Release builds are made by GitHub Actions, `gh attestation verify hoi4-presence.exe --repo nightbuffer/hoi4-presence` checks a download came from there.

## Linux

Static binary, should run on any distro. Finds the game whether it's the native version, Proton or Flatpak Steam.

The tray icon needs a panel with StatusNotifierItem support (KDE, XFCE, Cinnamon, LXQt, or GNOME with the AppIndicator extension). Without one it still works, you just don't get the menu. The first-run question needs `kdialog` or `zenity`, otherwise it's a no.

So far only tested on Fedora, with a fake process standing in for the game.

## How it works

It looks at which files the game has open, the same list Process Explorer or `ls /proc/<pid>/fd` show, and reads your save file: the header, then your country's politics for the leader's ideology (Conservatism rather than Democracy). That part is found once per session by reading through the save, after that each autosave is one or two 64 KB reads. Untick "Leader's ideology" to show the party's ideology and skip it. It never touches the game itself. Because of that:

- country and date update when the game saves, so with autosave off the date stays where you loaded
- on a new campaign it doesn't know your country until the first save
- same in multiplayer
- screens that don't open any files (settings, achievements) don't change anything

Country names come from the game's localisation, so formables, cosmetic names and mod countries show up as they do in game. Flags only exist for vanilla countries for now. Discord needs an image URL, so they're hosted on this repo's GitHub Pages (`docs/flags`). If you want flags for your mod added, open an issue.

## Files

- settings: `%APPDATA%\hoi4-presence\config.toml` or `~/.config/hoi4-presence/config.toml`
- log: `%LOCALAPPDATA%\hoi4-presence\log.txt` or `~/.local/state/hoi4-presence/log.txt`

Attach the log when reporting a bug.

To uninstall, untick start on login in the menu, quit, then delete the exe and those two folders.

## Building

Needs Rust 1.92 or newer.

    cargo build --release
    cargo test

The tests replay recorded sessions of the real game (vanilla with mods, multiplayer, The New Order), so HOI4 doesn't need to be installed.

Flags and the small icons are converted from the game files with:

    cargo run --release -p export-flags -- "<game folder>" docs

Not made by or affiliated with Paradox Interactive.

GPL-3.0-or-later, see [LICENSE](LICENSE).
