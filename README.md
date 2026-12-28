# xmip-core-archive

The archive capability: where retained data goes last. An `ArchiveStore`
takes an `ArchiveItem` — a data type, an identifier, the bytes and the
metadata pairs — and answers an `ArchiveReceipt` it restores the item from.
The store keeps it, the archive owner decides what becomes of it, and Xmip
never deletes (ADR-0040). Archive moves already-retained data on a schedule
and no Message waits for it, which is why it is an Operation and retention
is not (`doc/architecture/repository-model.md` section 1). A node with
the Storage role archives its audit once kept its retention window, in the file
archive ([built, in the assembled service](../../../../doc/architecture/estate-map.md#retention-archiving)).

Each store is a technology mounted under this repository, and
`architecture.toml` names them: `file` and `parquet` on a file system,
`sql` as a script, `sqlite` in one file, `postgresql`, `mssql` and
`mariadb` in a server's table, and `aws-s3`, `azure-blob` and
`google-cloud-storage` in an object store. What they share lives here
rather than in ten copies (ADR-0044):

| Module | What it holds |
| --- | --- |
| `metadata` | the pairs as one text, for a column |
| `sidecar` | the TOML metadata a store laid out by name keeps beside the bytes |
| `timestamp` | when an item was archived |
| `layout` | where a store laid out by name puts an item, and its safe file name |
| `named` | the one rule of a store laid out by name: created, never written over |
| `whole` | a file created whole on a file system, and the sweep of what a dead process left |
| `directory` | the `file://` receipt of every archive on a file system |
| `checksum` | the SHA-256 (Secure Hash Algorithm) of the bytes a receipt carries, and its check |
| `sql` | the one archive in a SQL server's table, `SqlArchive<D>` |
| `location` | a receipt read back |

## A store laid out by name

An archive whose items sit under names — a directory, a bucket, a
container — keeps an item as two objects: its bytes at
`<prefix>/<data_type>/<identifier>` and its TOML sidecar at
`<prefix>/.meta/<data_type>/<identifier>`; a data type beginning with `.`
is refused. **An archived item is never written over** (ADR-0040,
amendment 2026-11-19). The store implements `Named` — create an object
only where none is, read one, a key's location and back — and
`named::archive` creates the metadata first, as the claim, then the bytes,
and answers the receipt only after both. An identifier archived again with
the same bytes answers the same receipt; with other bytes it is refused;
an archive stopped between the two is completed by its repeat. A restore
reads the metadata first and refuses a name without it.

On a file system a file is created whole and never over another by
`whole`: written beside its name, held by its process while it is open
(`file::held`, from `xmip-core-library-file`), synced, hard-linked to the
name and its directory synced (`file::synced::directory`). A process that
dies between the write and the link leaves the written file under its
mark, `<name>.xmip-archiving.<process>.<count>`, never at the name. A
process's first write into a directory starts a sweep of it, on a thread
of its own beside the write, which removes every such file there that no
process holds (ADR-0040, amendment 2026-11-20): the operating system has
closed what a dead process held and still holds what a live one writes,
so a file another archive is writing is never removed.

An archive on a file system — the file and the Parquet archives — answers
one receipt (`directory::Directory`): `file:///<root>/<key>` and the
SHA-256 of the bytes, its key read back only where every segment names a
file under the root. Every restore refuses bytes whose SHA-256 is not the
receipt's, nor the metadata's where a store keeps one (`checksum::verify`).

## A store in a server's table

`sql::SqlArchive<D>` is the store, the row, its INSERT and SELECT and the
receipt, `<scheme>://<server>/<database>/<table>?id=<n>`. Each server's
technology gives it a `sql::Database`: the SQL dialect it speaks, from
`xmip-core-library-sql`, the one its session reads where that may differ
(`Database::dialect`: MariaDB under `NO_BACKSLASH_ESCAPES`), and its
connection. On a server the table is the operator's to create; SQLite
creates its own.
