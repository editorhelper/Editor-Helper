---
name: editor-helper-coding
description: Coding, debugging, refactoring, testing, and security rules for the Editor Helper client and server projects.
---

# Editor Helper Coding Skill

## Core standard

Prioritize correctness, security, maintainability, and verified behavior over speed. Work with the existing architecture and make the smallest complete change that solves the task.

## Repository boundaries

- Client: `..\Editor Helper Client`
- Server: `..\Editor Helper Server`
- Telegram bot source: `..\Editor Helper Telegram Bot`

The Telegram bot is a linked source compiled by the server. Keep one bot, one token, and one polling loop.

## Engineering rules

1. Read the relevant implementation and tests before editing.
2. Reuse existing services, models, persistence, API contracts, and test helpers.
3. Do not rewrite working components without a concrete correctness reason.
4. Keep public API response shapes compatible unless the task explicitly changes them.
5. Keep secrets out of source, client settings, logs, tests, and documentation examples.
6. Treat client-side visibility as convenience only; enforce authorization on the server for every protected operation.
7. Validate external input, file names, paths, sizes, URLs, IDs, and enum values at the server boundary.
8. Use cancellation tokens for network, file, Telegram, and database operations.
9. Do not swallow exceptions silently in security-critical or data-mutating paths. Return safe user-facing errors while logging useful non-secret diagnostics.
10. Preserve SQLite data, session revocation, role restrictions, audit records, and last-Owner protection.
11. Do not add a second Telegram bot, polling service, token, or parallel user/role system.
12. Avoid unnecessary dependencies; check .NET 8 compatibility before adding one.

## Authentication and authorization

- Telegram identity must be proven by a server-verified Telegram update or official signed mechanism.
- Never trust a Telegram ID, username, role, or permission supplied by the client.
- Store only protected session material on the client; use Windows DPAPI for client session tokens.
- Keep Development login and legacy admin-token access explicitly Development-only.
- Owner identity comes from server configuration, never from client data.
- Admin and Owner operations must re-check current server-side role at execution time.
- Dangerous Telegram callbacks require a short-lived, user-bound, one-time confirmation ticket.

## Testing workflow

After focused changes:

1. Build the affected project.
2. Run the smallest relevant test target.
3. Run the full server suite for server/auth/API/storage/Telegram changes.
4. Run the full client suite for client/service/UI changes.
5. Confirm the existing catalog, download, checksum, and Telegram mock integration still pass.
6. Report failures honestly; never claim a manual Telegram or VPS check was performed without real credentials/environment.

Expected commands:

```powershell
dotnet build "..\Editor Helper Server\EditorHelper.Server.sln"
dotnet run --project "..\Editor Helper Server\tests\EditorHelper.Server.Tests\EditorHelper.Server.Tests.csproj"
dotnet build "..\Editor Helper Client\EditorHelper.sln"
dotnet run --project "..\Editor Helper Client\tests\EditorHelper.Tests\EditorHelper.Tests.csproj"
```

## Code quality

Match surrounding naming and style. Keep methods focused, avoid duplicated business rules, and add comments only for non-obvious constraints. Do not leave debug output, temporary files, process notes, or generated secrets in the repository.
