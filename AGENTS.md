# Agent instructions

## Keep private information private

Private information must never appear in this repository or on its GitHub pages. That covers code, tests, test data, code comments, documentation, commit messages, PR titles and descriptions, review comments, and issues.

Private information includes:

- Anything from private repositories: their names, owners, branches, files, users, PR titles, and any of their content. Don't reference their PRs or issues either, not even by number or URL.
- Anything from other private projects, documents, notes, or conversations, including other agent sessions.
- Details of the maintainer's machines: real usernames, home directory paths, hostnames and domain names, IP addresses (LAN or public), and install paths.
- Game and account data: real save files and their contents, Steam IDs, character and world names, and server names or passwords.
- Personal details such as email addresses. The git author line on commits is the only exception.

When a bug was found through private information, describe it in generic terms and reproduce it with made-up data, such as `C:\Users\example`, `example-world`, `example.com`, or an address in a documentation range such as `192.0.2.0/24` (RFC 5737). Home networks often use private ranges such as `192.168.1.0/24`, so a made-up private address can match a real machine; use one only when the code cares about LAN addresses, as the `lan_url` tests do.
