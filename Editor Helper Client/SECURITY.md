# Security Policy

## Supported versions

Only the latest release receives security fixes. The app updates itself from
GitHub Releases — keeping it current is the supported state.

## Reporting a vulnerability

**Do not open a public issue for security problems.**

Use [GitHub private vulnerability reporting](https://docs.github.com/en/code-security/security-advisories/guidance-on-reporting-and-handling-security-vulnerabilities)
(Report a vulnerability button on the Security tab), or email the maintainer
directly. Include:

- description of the issue and its impact,
- steps or proof-of-concept to reproduce it,
- affected component (client, server, or update pipeline),
- the version you tested against.

You will get an acknowledgement within a few days. Please avoid public
disclosure until a fix is released.

## Security model (what is and isn't protected)

**Client:** holds no secrets by design. The session token is DPAPI-protected
per-user; the device identity key never leaves the machine in clear. Anyone
can decompile the client (the source is open) — nothing in it grants
privileges.

**Server:** every privileged operation re-checks the role at execution time
from a server-verified session. Client-supplied Telegram IDs, usernames and
roles are never trusted. SSRF guard rejects private/link-local/CGNAT
addresses on external file URLs including after redirects. Rate limits apply
per route tier; request body sizes are capped per endpoint class. Admin and
Telegram secrets live only in server environment variables or the
gitignored `server-data/`.

**Updates:** the client asks our server (never GitHub directly) and the
server decides what the account may see. A release is offered only if CI
published all three artifacts for it: the installer, a `.sha256` checksum and
a `.sig` signature. The client accepts an installer only when both checks pass:

- the SHA-256 matches (catches corruption in transit), and
- the ECDSA P-256 signature verifies against a public key built into the
  client (`Services/UpdateTrust.cs`). The private key exists only in the CI
  secret `UPDATE_SIGNING_KEY`. The signature covers the version, the file's
  SHA-256 and its name, so an old signed installer cannot be passed off as a
  newer version and a swapped file cannot reuse a valid checksum.

The download goes to a `.part` file and is renamed only after verification, so
an interrupted or rejected download never leaves something that looks like an
installer. The client talks to the server over HTTPS (plain HTTP only for
localhost), and never executes commands from release notes or metadata. The
GitHub token for the private beta repository lives only on the server.

Beta access is checked by the server on every request (metadata, installer,
checksum and signature alike): revoking `is_beta_tester` cuts it off at once.
Every installer download is written to the audit log.

The installer replaces files transactionally: a failure at any step restores
the previous version, and an installer killed halfway finishes the rollback on
its next start. Only files listed in the install manifest are ever removed.

**Known limitation:** installer binaries are not Authenticode-signed (no
code-signing certificate), so Windows SmartScreen shows its standard "unknown
publisher" prompt on the first manual install. Updates delivered through the
app are not affected: they are verified by the signature above, which is
independent of Authenticode.
