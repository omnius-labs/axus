# Pre-migration state

`owner/sqlite.db` was written by the daemon built from commit `a566d90`, before the owner store moved into the engine.
It holds one owner (`owner` / `fixture-password`) and one session whose bearer token is
`d37d8663f48dd8ab6075e74358fdc278bc8bccde000d6ab7487647f999ab6fc9`. The database stores only the SHA3-256 of that token.

The session's `expires_at` was changed to `2100-01-01 00:00:00` so the fixture does not expire.
The file was checkpointed and switched to the rollback journal so that one file carries the whole state.

Staged uploads are not part of the fixture: a publication row records the absolute path of its staged file, so that state
cannot move to another directory. The test creates its partial upload through the router instead.
