# Mod Remote

Manage the game mods on your gaming PC from your phone's browser. For now it
supports [Enshrouded](https://store.steampowered.com/app/1203620/); more games,
like Skyrim, may follow. It is one small program that runs on
the PC and serves a page on your home network. From that page you can:

- see the installed mods
- turn mods on and off
- upload a mod zip (e.g. downloaded from Nexus Mods on the phone)
- delete mods
- back up the save games, and look through and download the backups

It works with three kinds of mods:

- **EML mods**, for [EML](https://brabb3l.github.io/kfc-parser/eml/), the
  Enshrouded Mod Loader: folders with a `mod.json` in `<game>/mods/`.
- **ASI mods**, for the
  [Ultimate ASI Loader](https://github.com/ThirteenAG/Ultimate-ASI-Loader):
  `.asi` files, usually in `<game>/Scripts/`, with any files of theirs. See
  [ASI mods](#asi-mods) below.
- **Greeneye mods**, for the
  [Greeneye Loader](https://github.com/Greeneye0/greeneye-loader-enshrouded):
  folders with a `mod.json` and a DLL in `<game>/greeneye/`. See
  [Greeneye mods](#greeneye-mods) below.

For EML mods:

- **Turning a mod off** moves its folder to `<game>/mods-disabled/`, which EML
  doesn't read. EML has no list of enabled mods of its own.
- **Uploading a mod you already have** (the same id in its `mod.json`,
  whatever its folder is called) asks before replacing it. The old copy goes
  to `<game>/mods-backup/`, which nothing clears out, so delete old copies
  there once you don't need them.
- **While Enshrouded is running**, changes are refused, because the game only
  reads mods when it starts.
- **Shroudtopia mods** and **Kiln mods** are not supported. For a mod
  with several downloads, upload the one for EML, the ASI
  loader or the Greeneye Loader.

### Installing EML

EML is a `dbghelp.dll` next to `enshrouded.exe`, which the game loads and
which then loads the mods. If it's missing, the page offers to install it:
the PC downloads EML v0.2.0's `dbghelp.dll` from
[its GitHub release](https://github.com/Brabb3l/kfc-parser/releases/tag/v0.2.0)
with `curl`, which Windows 10 and 11 come with (on Linux, install your
distribution's `curl`). The download must match the SHA-256 pinned in
Mod Remote, so a newer EML comes with a newer Mod Remote.

- If the game's folder has a different `dbghelp.dll`, e.g. another EML version
  or another tool's DLL, the page offers to replace it. The old file goes to
  `<game>/mods-backup/dbghelp-<time>.dll`.
- If EML is installed as `dinput8.dll`, which EML's docs suggest when
  `dbghelp.dll` gives trouble or another tool uses it, it's left alone, and so
  is any `dbghelp.dll` next to it. The Ultimate ASI Loader (below), which
  also goes by `dinput8.dll`, isn't taken for EML.
- The save games are backed up first (see below). If that fails, EML isn't
  installed.

### ASI mods

An uploaded zip with no `mod.json` but an `.asi` file in it is an ASI mod.

- **Where its files go:** the zip's `Scripts` or `plugins` folders keep
  their layout, also inside a folder named after the mod. A zip with just an
  `.asi` file goes into `<game>/Scripts/`, with the files and folders next
  to it. These are left out:
  - directly in the `Scripts` or `plugins` folder, or next to a lone `.asi`
    file: READMEs, `.txt` files and other documents not named after an
    `.asi` file in the zip, and a `fomod` folder, which is for mod managers.
    Many zips have these under the same names, and two mods can't share a
    file.
  - next to a lone `.asi` file: DLLs and programs, e.g. a copy of the ASI
    loader, and `.asi` files in the folders next to it, which may be other
    variants of the mod.
  - `Scripts` or `plugins` folders without an `.asi` file that aren't next
    to the one with the mod's, e.g. `Optional/Scripts`, which may be a
    preset.
  - the loader's own `global.ini`, which it reads directly in `Scripts` or
    `plugins`. A mod's file of that name further down is installed.
  - anywhere in the zip: `.asi.disabled` files, and `.cxx` files, which
    aren't supported: the ASI loader would compile and run them, also with
    the mod turned off.

  The page names what was left out, except for the metadata that macOS adds
  to zips. A zip with an `.asi` file next to a `Scripts` or `plugins` folder,
  made to be extracted into the game's folder, is refused. So is one with
  `.asi` files in the `Scripts` or `plugins` folders of different folders,
  e.g. `Fast/Scripts` and `Slow/Scripts`: they may be variants of the mod,
  and the ASI loader would load all of them. Other zips that may
  have variants of the mod are refused too:
  - if two `.asi` files in those folders have the same name, e.g.
    `Scripts/Mod.asi` and `Scripts/Optional/Mod.asi`.
  - if another `.asi` file is as near the top as the folder that has `Scripts`
    or `plugins` in it, or nearer, e.g. `Mod.asi` and
    `Optional/Scripts/Mod.asi`.
  - if there's neither folder, and the `.asi` files nearest the top are in
    different folders, e.g. `Fast/Mod.asi` and `Slow/Mod.asi`.

- **Never overwrites** a file that isn't the mod's own: the upload is
  refused instead, also if the file is another mod's and is missing. A
  settings file named after the mod's `.asi` file, e.g. one the mod wrote
  when it ran, doesn't stop the upload: it's kept, and is part of the mod
  from then on, also if the zip has no such file, so deleting the mod
  deletes it. A settings file with any other name is kept the same way if
  the zip has it too, and it's in a subfolder of `Scripts` or `plugins`
  that only this mod uses: one with its files in it, or named after its
  `.asi` file. The other exception is replacing a mod you put there by hand:
  Mod Remote can't know which files were its, so files the new version also
  has are replaced (settings files are kept) and are part of the mod from
  then on. The page names them. A file named after another mod's `.asi` file
  still stops the upload.
- **What was installed** is recorded in `<game>/.modremote-asi/`, so that
  deleting the mod deletes its files. An ASI mod you put there by hand
  is listed too, by its `.asi` file; deleting it deletes just that file.
- **Turning a mod off** renames its `.asi` files to `.asi.disabled`, which
  the loader skips. Its settings stay where they are. If a file is there
  under both names, the page says so, and the mod can't be turned off until
  you delete one of them.
- **If an `.asi` file goes missing**, e.g. because antivirus software removed
  it, the page says so. Upload the mod again to bring it back.
- **Uploading a mod you already have** (an `.asi` file of the same name)
  asks before replacing it. The old copy goes to
  `<game>/mods-backup/asi-<name>-<time>/`. A settings file (`.ini`, `.cfg`,
  `.json` and the like) you changed since it was installed is kept, and so
  is every settings file of a mod you installed by hand; the new version's
  copy, if it has one, isn't installed then. If the new version's `.asi`
  file goes into another folder, the kept settings files named after it
  move there too. A zip that shares an `.asi` file with a mod, e.g. a
  helper, but lacks the one that mod is named after isn't a version of it:
  the upload is refused, and you'd have to delete that mod first.
  If replacing removes an `.asi` file that the zip has none of the same name
  for, the page names it when it asks. It may be another mod's: if you
  install a helper by itself first, a mod that comes with it is listed under
  the helper's name, and so another mod with the same helper would replace
  it.

### Greeneye mods

Greeneye mods, e.g. The Worst Map Mod or HD Map and Minimap, come in zips made
to be extracted into the game's folder, with the loader in them.

- **Where its files go:** everything in the zip's `greeneye` folder keeps its
  layout, also inside a folder named after the mod. That includes files for
  another mod's folder: HD Map's pictures go into The Worst Map Mod's,
  whether or not that mod is installed. A zip of just the mod's own folder
  works too. The rest is left out, e.g. READMEs and the `kiln` folder, which
  is for another mod loader, and the page names it. Versions for dedicated
  servers are refused. Folders and files that are already there are used in
  whatever case their names have, on Linux too.
- **The Greeneye Loader** is installed from the zip if it's missing, or if the
  zip's is newer. It's a `dbgcore.dll` next to `enshrouded.exe`, and works
  alongside the other loaders' DLLs. The save games are backed up first, and
  an older loader goes to `<game>/mods-backup/`. It stays when the last mod is
  deleted. Another tool's `dbgcore.dll` is left alone, and the upload is
  refused. Under Proton, the loader has to be `dinput8.dll` instead, which is
  also the Ultimate ASI Loader's name, so there you can have ASI mods or
  Greeneye mods, not both.
- **What was installed** is recorded in `<game>/.modremote-greeneye/`. A file
  that's part of another mod is never overwritten, unless it was damaged or
  changed and the zip has the version that the other mod came with: then it's
  repaired, the page names it, and the changed one goes to
  `<game>/mods-backup/`. Changed settings files stay. Mods you put there by
  hand are listed too, but which files are theirs isn't known: if an upload
  replaces a file that may be one of them, because no upload put it there or
  it has changed since, the page names it, and the old one goes to
  `<game>/mods-backup/`.
- **Turning a mod off** sets `"enabled": false` in its `mod.json`, which the
  loader goes by. No file moves, so other mods still find theirs.
- **Uploading a mod you already have** asks before replacing it. The files
  that change go to `<game>/mods-backup/greeneye-<id>-<time>/`. Settings files
  you changed, files the mod wrote itself, and whether it's off are kept. A
  file that the new version no longer has goes there too, but stays in place
  if it was there before the mod or has changed since, as it may be from a mod
  you installed by hand.
- **Deleting a mod** deletes its whole folder, with its settings, and its
  files in other mods' folders, but not other mods' files in its own. For
  that, Mod Remote has to have installed the other mod. Before it deletes
  them, the page names the files in the folder that it didn't put there, and
  the mod's files, there or in other folders, that were there before it or
  have changed since, as they may be from a mod you installed by hand.
  Changed settings in the mod's own folder aren't named.
- **A Greeneye mod in `<game>/mods/`**, where older versions of Mod Remote put
  it by mistake, doesn't load. The page says so, and uploading its zip again
  moves it to the right place.

### Installing the Ultimate ASI Loader

Some mods are ASI mods: `.asi` files, which the
[Ultimate ASI Loader](https://github.com/ThirteenAG/Ultimate-ASI-Loader)
loads, rather than EML. It is a `dinput8.dll` next to `enshrouded.exe`, and
works alongside EML. If it's missing, the page offers to install it the same
way as EML: the PC downloads v10.1.4's `Ultimate-ASI-Loader-NoPDB_x64.zip`
from
[its GitHub release](https://github.com/ThirteenAG/Ultimate-ASI-Loader/releases/tag/v10.1.4),
checks it against the pinned SHA-256, backs up the save games and installs
the `dinput8.dll` from it.

- A loader you installed yourself counts, in any version.
- If the game's folder has another tool's `dinput8.dll`, e.g. EML's,
  Kiln's or the Greeneye Loader, it's left alone, and the page says that ASI mods won't load.

### Backing up save games

Before EML or the ASI loader is installed, and whenever you press **Back up save games** on the
**Backups** tab, the save games are copied into a new folder,
`saves-<UTC time>/` in `%LOCALAPPDATA%\modremote-save-backups` (on Linux,
`~/.local/share/modremote-save-backups`), or in `save-backups` in the
`--config-dir` folder if one is given. That folder survives uninstalling
the game, which deletes the game's folder, and uninstalling Mod Remote, and
a roaming Windows profile doesn't sync it. Nothing deletes old
backups, so delete them once you don't need them. It's refused while
Enshrouded runs, since the game could be writing its saves. If the game
starts during the copy, the backup is kept, but it may hold a half-written
save: `game-started.txt` in it says so, and the **Backups** tab marks it.

Every one of these that exists is copied:

- `saved-games/`: the game's own `<user>\Saved Games\Enshrouded`, both
  where Windows says the Saved Games folder is (e.g. moved into OneDrive)
  and in the usual place (as `saved-games-2/` if both exist), or on Linux
  the same folder in Proton's prefix,
  `steamapps/compatdata/1203620/pfx/drive_c/users/steamuser/Saved Games/Enshrouded`
  in the library the game is in.
- `steam-userdata-<account>/`: Steam Cloud's copy,
  `Steam/userdata/<account>/1203620`, for each Steam account on the PC.
  Once the game's own saves are copied, a Steam Cloud copy that can't be
  copied (e.g. another account's, or a file Steam holds open while it
  syncs) is left out instead of failing the backup, and listed with the
  reason in the backup's `skipped.txt` and the log. The page names the
  copies left out.

While a backup is being copied, its folder is called
`.partial-saves-<UTC time>/`. One that keeps that name was cut short, e.g. by
the PC losing power, and can be deleted. The exception is when the page and
the log say that the copy was kept because it couldn't be renamed, e.g.
because another program had a file in it open. That copy is complete: remove
`.partial-` from its name to use it as a backup.

The **Backups** tab lists the complete backups, newest first. Folders open,
files download, and **Download zip** gets a whole backup, without any empty
folders. That works while the game runs too. **Refresh** loads the listing
again, e.g. after the PC couldn't be reached. The page can't delete or
restore a backup.

To restore, quit the game and Steam, and copy a folder's contents back.

## Security

Anyone on your Wi-Fi can reach the page, so it asks for a PIN.

- You choose the PIN in a browser on the gaming PC itself. Setup is refused
  from any other device.
- Each phone logs in once and stays logged in.
- After 5 wrong PINs, each within a day of the one before, logins are
  refused for a minute. Each time that happens again the wait doubles, up
  to a day, until the right PIN is entered. This counts every device's
  wrong PINs together, so if someone else's keep you out, log in on the PC
  itself: the wait doesn't apply there, and the right PIN ends it for
  everyone. Restarting the program ends it too.
- The page only answers when opened by the PC's IP address, or as
  `localhost` on the PC. Names like `my-pc.local` are refused, so that
  other web pages can't reach the server through a name of their own (DNS
  rebinding).
- `modremote --reset-pin` forgets the PIN and logs out every device. A
  server that is already running picks that up; it needn't be stopped. On
  Windows the program isn't on the PATH and has no console, so run it as
  below, which waits for it to finish; it reports what it did in the log:

  ```powershell
  Start-Process -Wait "$env:LOCALAPPDATA\modremote\modremote.exe" --reset-pin   # result in %APPDATA%\modremote\server.log
  ```

Don't forward the port to the internet: the page uses plain HTTP.

### Behind a reverse proxy

To serve the page over HTTPS under a name, run a reverse proxy such as
Caddy on the PC, have the program listen on the loopback alone, and tell it
the name:

```
modremote --listen 127.0.0.1:8787 --proxied-as modremote.example.home
```

Requests for that name are then let through, but changes only from
`https://modremote.example.home`. Give just the name, without a scheme,
port or path; `localhost` and addresses are refused. The proxy has to serve
HTTPS on the default port, 443: phones are told to open
`https://modremote.example.home/`, without a port. A request for that
name, or one that carries `X-Forwarded-For`, `Forwarded` or another header
only proxies set (`X-Forwarded-Host`, `X-Forwarded-Proto`, `X-Real-IP`),
never counts as the PC's, so phones coming
through the proxy can't set the PIN and their wrong PINs count toward the
wait. A browser on the PC that opens `http://localhost:8787` directly still
counts as the PC. With `--proxied-as`, nothing else does: not
`127.0.0.1`, and not the PC's LAN address, so that a proxy that rewrites
`Host` to its upstream address can't pass phones off as the PC either. A
`--listen` address other than `127.0.0.1`, `[::1]` or `0.0.0.0` is refused
with `--proxied-as`, as it would leave no `localhost` to set the PIN at.

The proxy has to pass on the name it was asked for in `Host`. Caddy's
`reverse_proxy` does that and sets `X-Forwarded-For` as it is. nginx needs
both set in the `location`:

```
proxy_pass http://127.0.0.1:8787;
proxy_set_header Host $host;
proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
```

Point the proxy at `127.0.0.1` (or `[::1]`), never at `localhost`. A proxy
whose upstream is `localhost` and that sets none of those headers, such as
nginx with only `proxy_pass http://localhost:8787;`, sends what the PC's
own browser sends, so the program can't tell its phones from the PC.

## Install on Windows

1. Copy `modremote.exe`, `install.ps1` and `uninstall.ps1` to the PC,
   all in one folder (see "Build" below for where they come from).
2. Open PowerShell in that folder (in Explorer, type `powershell` in the
   address bar and press Enter) and run:

   ```powershell
   powershell -ExecutionPolicy Bypass -File install.ps1
   ```

   Running it this way keeps its messages and any error on screen; right-click
   → **Run with PowerShell** closes the window as soon as it ends.

   Add `-GameDir "D:\SteamLibrary\steamapps\common\Enshrouded"` if the game
   isn't found automatically, or `-Port 8787` to pick a different port.
   Running the script again, e.g. to update the program, keeps these unless
   you give them again; `-FindGame` goes back to finding the game.

3. The script:
   - copies the program to `%LOCALAPPDATA%\modremote`
   - starts it at every logon (with no window), through a scheduled task
     of your own, "Mod Remote (<your user name>)". Not through the Startup
     folder, which only Explorer runs: a PC whose shell is something else,
     such as Steam's Big Picture, would never start it.
   - lets the program through the firewall on **private** networks, from
     the PC's own subnet only (it asks for administrator rights for this,
     unless PowerShell already has them, as over ssh as an administrator).
     A phone on another subnet, as with some guest or mesh Wi-Fi, can't get
     through. It also removes rules that block the program, which Windows
     adds when its own firewall prompt for it is cancelled.
   - starts the program now through that task, so in your desktop session
     even when the script runs over ssh (if you aren't logged on at the PC,
     it starts at your next logon instead)
4. A browser opens on the PC so you can choose a PIN. The page then shows the
   address to open on your phone, e.g. `http://192.168.0.29:8787`.

Windows must treat your Wi-Fi or Ethernet as a _Private_ network for the
phone to reach the PC. The log is in `%APPDATA%\modremote\server.log`.

The program looks up the phone address only when it starts. If the network
wasn't up yet at logon, the page and the log don't show it; running
`install.ps1` again restarts the program, which fixes that.

Where something else starts the program at logon, such as an updater that
installs a new build first, add `-NoAutostart`. The script then copies the
program, lets it through the firewall and removes the logon task (or an
older install's Startup shortcut), but registers nothing and starts
nothing; `-GameDir`, `-FindGame` and `-Port` are left to whatever starts it.
With no task or shortcut left to read them from, a later run without
`-NoAutostart` goes back to port 8787 and to finding the game through Steam,
unless `-GameDir` and `-Port` are given again.

## Install on Linux

```sh
install -Dm755 modremote ~/.local/bin/modremote
install -Dm644 modremote.service ~/.config/systemd/user/modremote.service
systemctl --user daemon-reload
systemctl --user enable --now modremote
```

1. Open `http://localhost:8787` on the PC to choose a PIN.
   `journalctl --user -u modremote` shows the address to open on your phone.
   If it doesn't, the network wasn't up yet when the service started;
   `systemctl --user restart modremote` fixes that.
2. If a firewall is on, open TCP port 8787 to your local network. For
   example, if your network is `192.168.1.x`:
   `sudo ufw allow from 192.168.1.0/24 to any port 8787 proto tcp`.
   `ip -4 addr` shows your network's range.
3. The game is found in Steam's libraries, including Flatpak Steam. If it
   isn't, add `--game-dir <folder>` to `ExecStart`.
4. Under Proton, EML needs this Steam launch option for Enshrouded (the page
   shows it too):

   ```
   WINEDLLOVERRIDES="dbghelp=native,builtin" %command%
   ```

   With the Ultimate ASI Loader or the Greeneye Loader, add `dinput8` too:
   `WINEDLLOVERRIDES="dbghelp,dinput8=native,builtin" %command%`.

To update, run the `install` line for `modremote` again, then
`systemctl --user restart modremote`: the service keeps running the old
program until it restarts.

## Options

```
--game-dir <DIR>     the Enshrouded folder, with enshrouded.exe (default: found through Steam)
--listen <ADDR>      address and port to serve on (default: 0.0.0.0:8787)
--config-dir <DIR>   where the PIN and sessions are kept, and on Windows the log;
                     given, it holds the save backups too
                     (default: %APPDATA%\modremote or ~/.config/modremote)
--no-browser         don't open the PIN setup page on start
--proxied-as <NAME>  the name a reverse proxy on this PC serves the page under
                     over HTTPS on port 443 (see "Behind a reverse proxy")
--reset-pin          forget the PIN and log out every device, then exit
```

The Windows build has no console, so `--help` and mistakes in the options
go to `%APPDATA%\modremote\server.log` instead. The options are listed here
too.

`MODREMOTE_EML_URL`, if set, is where EML is downloaded from instead of
GitHub, e.g. a mirror. The file must still match the pinned SHA-256. Don't
put a password in it: the URL is logged, and shown on the page when the
download fails. The tests download EML the same way from a local server,
since they have no network.

## Build

Everything builds with Bazel on Linux, including the Windows `.exe`. The C
toolchain is the hermetic `llvm` module, which cross-compiles for Windows
(MinGW). Rust targets `x86_64-pc-windows-gnullvm`. Each build is a single
file with the page built in.

```sh
bazel test //...                          # all tests
bazel build -c opt //packaging:linux      # bazel-bin/packaging/linux/
bazel build -c opt //packaging:windows    # bazel-bin/packaging/windows/
bazel build --config=lint //...           # clippy
```

If your Bazel settings keep build outputs remote (`--remote_download_minimal`),
add `--remote_download_toplevel` so the binaries end up in `bazel-bin`.

Layout:

- `app/core`: the JSON types shared by the server and the page.
- `app/server`: the axum server. The main modules:
  - `mods.rs`: listing, turning mods on and off, deleting.
  - `install.rs`: installing from zips.
  - `asi_mods.rs`, `greeneye_mods.rs`: ASI and Greeneye mods, and `files.rs`
    for what they share.
  - `auth.rs`: the PIN and sessions.
  - `eml.rs`, `asi.rs`: installing EML and the Ultimate ASI Loader.
  - `greeneye.rs`: telling which Greeneye Loader is there.
  - `saves.rs`: backing up the save games.
  - `backups.rs`: listing and downloading the backups.
  - `gamedir.rs`: finding the game through Steam.
  - `game.rs`: checking whether the game is running.
- `app/web`: the page, in Leptos (client-side rendered), compiled to
  WebAssembly with wasm-bindgen.
- `packaging`: the files to copy to each PC. Each target builds the server
  for its own platform.
- `tools/platforms`: the Linux and Windows platforms, and the
  config_settings that the crates' `select()`s use. rules_rust's own don't include the gnullvm triple.

After editing a `Cargo.toml`:

```sh
bazel run @rules_rust//tools/upstream_wrapper:cargo -- update --workspace --manifest-path=$PWD/Cargo.toml
CARGO_BAZEL_REPIN=1 bazel mod tidy
```
