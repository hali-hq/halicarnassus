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
this machine on its first start (a few seconds). It doesn't update itself on
Linux: unpack a newer release over the old one, then restart it with
`systemctl --user restart halicarnassus` (or stop and start it). `hal
restart` doesn't pick up a new release unpacked over the running one.
Stopping it (`systemctl --user stop`, Ctrl-C) saves everything first, as
quitting the Mac app does.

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
