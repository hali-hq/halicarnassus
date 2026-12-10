# Running Halicarnassus on a Linux server

Halicarnassus can run without a window, on a Linux VM or any machine you can
SSH into, and serve its projects and threads to the phone app and the desktop
app. Threads, agents, plugins and the `hal` command run as they
do on the Mac; nothing is drawn.

## Install

Download `Halicarnassus-linux-x86_64.tar.gz` (or `-arm64`) from the
[releases](https://github.com/hali-hq/halicarnassus/releases) and unpack it:

```sh
mkdir -p ~/.local/opt
tar -xzf Halicarnassus-linux-x86_64.tar.gz -C ~/.local/opt
export PATH="$HOME/.local/opt/halicarnassus/bin:$PATH"   # add to your shell's profile
```

No Rust is needed: the plugins ship built, and the app compiles them for
this machine on its first start (a few seconds). Stopping it (`systemctl
--user stop`, Ctrl-C) saves everything first, as quitting the Mac app does.

Unpack it somewhere you can write to, as your own user (like
`~/.local/opt`): it updates itself by replacing that folder. It needs `curl`
and `tar` on the `PATH`.

## Updates

It looks for a newer release a minute after it starts and every 4 hours.
On a headless server (unlike the app with a window, which only offers it)
a newer one is downloaded at once, unpacked next to the install
(`.halicarnassus.new`), and goes in once nobody is using the server (two
minutes without input, nothing waiting for an answer): the folder is
swapped and the app restarts in place. Threads, agents and terminals keep
running and the process keeps its PID, so systemd doesn't notice; paired
phones and computers drop off for a few seconds and reconnect.

`hal update` shows what it found and why it can't install, if it can't;
`hal update install` puts a newer release in now, and `hal update
install-mode ask` makes it wait for that. `hal update channel off` stops
looking.

It only replaces a folder as the release unpacks it: named `halicarnassus`,
with `bin/halicarnassus`, `bin/hal`, `share/halicarnassus/plugins` and a
`VERSION` file naming the running version. Releases from before updates
came to Linux have no `VERSION`: unpack a newer one over them once by hand
and restart it (`systemctl --user restart halicarnassus`). A binary copied
elsewhere never updates itself.

The replaced folder is kept as `.halicarnassus.old` until the new version
has run for 15 seconds. If the new one doesn't start, it goes back the next
time it's launched: under systemd (`Restart=on-failure`), that's 5 seconds
later; run by hand, it's when you start it again. That version then doesn't
install by itself again (`hal update install` still installs it). If even
that fails, put the old folder back yourself:

```sh
cd ~/.local/opt
mv halicarnassus halicarnassus.broken && mv .halicarnassus.old halicarnassus
systemctl --user restart halicarnassus
```

Install and sign in to the agents you want to use (Claude Code, Codex…) as
the same user, the way you would on a laptop.

## Run it

```sh
halicarnassus --headless
```

Or as a systemd user service, which starts it at boot and restarts it if it
stops:

```sh
mkdir -p ~/.config/systemd/user
cp ~/.local/opt/halicarnassus/share/halicarnassus/halicarnassus.service ~/.config/systemd/user/
systemctl --user enable --now halicarnassus
sudo loginctl enable-linger "$USER"   # keep it running while you're logged out
```

Its data is in `~/.local/share/Halicarnassus` (`$XDG_DATA_HOME`), its logs in
`~/.local/state/Halicarnassus` (`$XDG_STATE_HOME`), and `hal log` shows what
it said since it started.

## Projects

Clients can start threads only in the server's projects:

```sh
hal project add ~/code/my-app
hal project                  # list them
hal project remove my-app    # archives its threads
```

## Connect a phone or another computer

Remote access goes over [Tailscale](https://tailscale.com): install it, sign
in as yourself (not with a tag), and let your user set up `tailscale serve`
once:

```sh
sudo tailscale set --operator="$USER"
```

Then, in a terminal on the server:

```sh
hal remote on       # let paired devices connect
hal remote          # how they reach it, and who's paired
hal remote pair     # shows a QR code and a pairing link
```

Scan the QR code in the phone app, or paste the pairing link in another
computer's **Settings → Remote** (**Add a computer**). `hal remote pair` waits
for the device, then asks you to check that the digits it shows match before
letting it in. When it's another computer running Halicarnassus, it warns
first: that computer will be able to use this server's threads and panels
(Background, Files, Tasks…, drawn here and shown there) as if you were sitting
at it. `hal remote` lists each paired device as a phone or a computer;
`hal remote forget <device>` unpairs one, which takes that back.

Turning remote access on and pairing devices work from a terminal on the
server, not from the app's own threads using `hal`, so an agent doesn't do it
in passing. That isn't a wall: anything running as your user on the server
(an agent's shell included) can reach what you can, so treat the server's
agents as you would on your own machine.
