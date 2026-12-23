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
  them; items of the login Keychain under this app's own name, "ZLO Blood", on macOS. It never reads the Rune
  app's.
- The gateway's `config.toml` and `webui-token` are only read. `webui-token` above 4 KiB is refused.

## Untrusted text

- Answers of the gateway are bounded (64 MiB; streams 1 MiB per line).
- Model output is drawn as text by the app's own Markdown reader; there is no HTML or script engine.
- Links open through the system's opener as one argument, never through a shell.
- Panels and pages that plugins describe are data for a fixed set of controls.

## Native code

`tls/tls_shim.c` and the patches to Blood's window host are C and run with the app's rights. The shim keeps
its connections in a fixed table with generations, so a stale handle finds nothing. `dev/tls-check --stress` runs it
under clang's address and thread checkers: 24 threads, 960 connections, some cut off by the other side, some
closed while being read (2026-12-22 on Linux, 2026-12-23 on macOS: no error, no race, no wrong byte).

An authority to trust besides the system's exists only in the command-line probe, for `dev/tls-check`: on macOS
`probe/anchor.c` overrides a weak function that answers "none" in the app.

## Still to look at

Recorded in [known-gaps.md](known-gaps.md) until done.
