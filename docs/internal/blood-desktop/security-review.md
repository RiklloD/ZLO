# Security review

Living document; it states what was looked at, not that the app is secure. Blood is a pre-alpha language: its
type system is no argument here, only the behaviour that was tested is.

## Transport

- **https** uses the operating system's OpenSSL (3 or 4, loaded at run time), on macOS its Network.framework,
  through `tls/tls_shim.c`. The
  shim always checks the certificate chain against the system's trust store and the name asked for, refuses
  anything older than TLS 1.2 and renegotiation, and offers no way to ask for less.
- `dev/tls-check` runs real servers and shows that a certificate for another name or address, from an unknown
  authority, self-signed, expired or not yet valid is refused, and so are TLS 1.1 and a server that speaks no
  TLS. Good ones pass, a 3 MB answer arrives whole, and an answer cut off without a goodbye is an error (on macOS only where the answer names its length or comes
  in chunks: see [inventory/macos.md](inventory/macos.md)).
- **http** is used only where the Rune app uses it: loopback, and addresses its transport rules allow for
  private networks and tailnets (`client/environments.blood`). There is no fallback from https to http.
- Deliberate difference from the Rune app: a refused certificate is named ("its certificate was refused"),
  where Rune says only that the engine isn't answering. Someone may be answering in its place, and the person
  should know.

## Secrets

- Bearer tokens are a type without a way to print it. Keys typed into fields go to the gateway and are cleared.
- Tokens of other computers: a file readable only by the person (mode 0600) on Linux, as the Rune app keeps
  them; items of the login Keychain under the name "ZLO" on macOS, where macOS gives them to apps with ZLO's bundle id
  and signature only: the Rune app's are read without a question, a stranger is refused (`dev/takeover-check`).
- The gateway's `config.toml` and `webui-token` are only read. `webui-token` above 4 KiB is refused.

## Untrusted text

- Answers of the gateway are bounded (64 MiB; streams 1 MiB per line).
- Model output is drawn as text by the app's own Markdown reader; there is no HTML or script engine.
- **Links**: only `http:`, `https:` and `mailto:` ones that are well formed go to the system's opener, as one
  argument and never through a shell (`app/link/opening.blood`, the same rules and test cases as Rune's own).
  Until 2026-12-23 this app passed on whatever address an agent had written, `file:` and other apps' schemes
  included, which can start a program; the review of that day found it.
- **Files** open by a path only where the person pressed one and the engine is this computer's. A path another
  computer's engine names is fetched through the gateway and the copy opens. Names and ids from the gateway are
  never used as a path.
- Panels and pages that plugins describe are data for a fixed set of controls.
- **Pictures** in a format that needs a large library of the system (SVG, AVIF, HEIC) are read by a second, short-lived process of
  this program, `zlo --picture`. A small file can ask such a library for hours of work or all of the memory; there it costs
  that process and nothing else. It has bounded processor time, bounded memory (Linux) and a time by which it is ended; it may not open a
  connection, start a program or write a file (seccomp on Linux, a sandbox profile on macOS). An SVG's links to other files
  and addresses are not followed. What comes back is pixels, at most as many as any other picture may have.
  Reading files stays allowed in it, for fonts and the libraries themselves: a hole in one of them could read a file of the
  person's, and has no way to send it anywhere but into the picture.
  macOS bounds no memory, so what ZLO does itself there before the drawer (`in_order` in `host/pictures_mac.m`, which writes a style
  sheet into the elements and takes out links to pictures elsewhere) is bounded by hand: no file the drawer refuses, none that names
  entities, and a limit on what a sheet may write.
  `dev/picture-check` runs the native half under clang's address checker with links out, broken files and endless ones.
- **Formulas** are bounded in length, in how deep they lie in each other, in the number of their parts and in a table's cells.
  What goes beyond stays as it was written.

## Native code

`tls/tls_shim.c` and the patches to Blood's window host are C and run with the app's rights. The shim keeps
its connections in a fixed table with generations, so a stale handle finds nothing. `dev/tls-check --stress` runs it
under clang's address and thread checkers: 24 threads, 960 connections, some cut off by the other side, some
used and closed by a second thread meanwhile (2026-12-23 on Linux: no error, no race, no wrong byte; on macOS the same
day, before the second thread also read and wrote).

On Linux the thread checker used to report, in about one run of eight, a read inside OpenSSL 4 (`ossl_ht_get`, the table
of algorithm names). It is a false alarm: that table is read without a lock on purpose, its entries are published with
release and read with acquire, and the checker cannot see that in a library not built for it. The certificate store
uses another setup of the same table, under a lock. Nothing is hushed: the test lets OpenSSL fill its table before
the threads start. With that 120 runs were clean, and three mistakes planted in a copy of the shim (a start not made once,
the table without its lock, two threads let into one connection) were each reported.

An authority to trust besides the system's exists only in the command-line probe, for `dev/tls-check`: on macOS
`probe/anchor.c` overrides a weak function that answers "none" in the app.

## The accessibility bus

On Linux the window asks its session whether a screen reader is on and says nothing before one is. Then every program on that
bus can read what the window shows and press its buttons, as in every other app, the Rune one included. Fields for keys and
tokens hold only dots there. `a11y_linux.c` answers questions from outside, so `dev/reader-check` asks it wrongly too, with
numbers out of range and things that are not there, under clang's address and undefined behaviour checkers.

## The microphone

Nothing listens unless the person pressed the mic, holds the push-to-talk key, or turned the wake word on, which is
off at first. One coordinator owns the microphone (`app/voice/coordinator.blood`), and tests hold that every end of a
session closes it. Recognition stays on the Mac unless the person allows Apple's servers. No sound is written
anywhere. What is heard has no `Show`, so it cannot be logged; it goes into the composer and nowhere else. The key
watch learns only that its one key moved, whether another modifier is down, and how many keys were pressed, never
which. A run without a window (`--snap`, `--drive`) has no microphone, key watch or speaker.

## Commands the app starts

Looked through one by one on 2026-12-23. All take their arguments as a list. Two go through a shell: the terminal
for `zlo triage` and a CLI's installer, whose command the person sees and starts with Enter, and the short wait
around `xdg-open`, which gets the path as an argument of its own. Administrator rights are used only by
"Sign in automatically", which writes one file: `sudo -n` where that needs no password, else the system's own
password dialog (`pkexec`); the app never sees a password.

## Known and accepted

- Files fetched from an engine are put into `/tmp/zlo` (`$TMPDIR` where it is set), as the Rune app does. On a
  computer several people use at once, another account could make that folder first.
- What a person drafts and the preferences lie in `~/.config/ZLO` with the system's usual rights, as in the Rune
  app; only tokens are 0600.

## Still to look at

The first day's installers and sign-ins, voice, and the macOS shims, once they are merged.
