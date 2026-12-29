//! An archive in a SQL server's table: [`SqlArchive`], one type for every
//! server, and the [`Database`] each server's technology gives it.
//!
//! One item is one row with the four columns every archive technology
//! carries — `data_type`, `identifier`, `bytes`, `metadata` — and
//! `archived_at`, when it was handed over. On a server the table is the
//! operator's to create; a file-based engine creates its own
//! ([`Database::prepare`]). An archive never deletes (ADR-0040): this one
//! inserts and selects, nothing else, and restoring creates nothing. The
//! receipt is `<scheme>://<server>/<database>/<table>?id=<n>`, and restoring
//! reads the table and the id from it on the store's own connection,
//! refusing a receipt of another server or database.
//!
//! An item is kept once, by its data type and identifier: archived again
//! with the same bytes, after an answer that was lost say, it answers the
//! receipt of the row already there, and with other bytes it is refused
//! (ADR-0040, amendment 2026-11-19). The table is looked in before the
//! INSERT, and again where the INSERT is refused: of two archives writing
//! one item at once, the table's unique constraint lets one through, and
//! the other finds its row.
//!
//! `PostgreSQL`, SQL Server and `MariaDB` each carried the store, the row, the
//! SELECT and the receipt until 2026-09-14, and the store until 2026-09-24;
//! `SQLite` carried all of it again until the same day. All of it is here
//! now (ADR-0044). What stays in the technology is the [`Database`]: the
//! SQL dialect it speaks (`xmip-core-library-sql`, which quotes an
//! identifier and a literal, writes the bytes and reads them back, and asks
//! for a new row's id), the moment's form, and the connection — the
//! server's transport technology, or the engine a file is opened with.

use std::borrow::Cow;
use std::fmt;
use std::marker::PhantomData;
use std::time::Duration;

use sql::Dialect;
use xcore::{Clock, SystemClock};

use crate::checksum::sha256_hex;
use crate::named::Claim;
use crate::{ArchiveError, ArchiveItem, ArchiveReceipt, ArchiveStore, location, metadata};

/// The table written to unless told otherwise.
pub const DEFAULT_TABLE: &str = "archive";

/// The column a row's id is in, which a receipt names.
pub const ID: &str = "id";

/// The columns an INSERT names, in the order it writes the values.
pub const COLUMNS: &str = "data_type, identifier, bytes, metadata, archived_at";

/// A row as a SELECT answers it: a cell is text or NULL.
pub type Row = Vec<Option<String>>;

/// Where a store connects and who it logs in as.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Server {
    /// `host:port`, or for a file-based engine the file as the path of a
    /// URI (`net::uri`): `/C:/xmip/archive.sqlite`.
    pub address: String,
    pub database: String,
    pub user: String,
    /// How long to wait on a server that stops mid-message.
    pub timeout: Option<Duration>,
}

/// What one SQL database does its own way: the dialect it speaks and how
/// it is reached. A technology implements it on a type of its own and hands
/// that type to [`SqlArchive`].
pub trait Database {
    /// The receipt's scheme: `postgresql`, `mssql`, `mariadb`.
    const SCHEME: &'static str;
    /// The SQL the server speaks.
    const DIALECT: Dialect;

    /// An open connection to the server.
    type Connection;

    /// What a login presents, as the technology takes it: the identity its
    /// node hands it, its secret read as each connection is made; `()` for
    /// a file-based engine, which asks for none. None is presented by
    /// default.
    type Identity: fmt::Debug + Default + Send + Sync;

    /// The SQL `connection`'s session reads: [`Database::DIALECT`] unless
    /// the session says otherwise — `MariaDB`'s under `NO_BACKSLASH_ESCAPES`
    /// — so the INSERT's literals are written as the server reads them, as
    /// the SQL transports write theirs (`transport::sql::Wire`, 2026-11-13).
    fn dialect(connection: &Self::Connection) -> Dialect {
        let _ = connection;
        Self::DIALECT
    }

    /// Make `table` ready on a fresh connection, before any statement:
    /// nothing for a server, whose table is the operator's to create; a
    /// file-based engine creates it where it is not there.
    ///
    /// # Errors
    /// Where the engine refused.
    fn prepare(connection: &mut Self::Connection, table: &str) -> Result<(), ArchiveError> {
        let _ = (connection, table);
        Ok(())
    }

    /// The moment `unix_seconds` after the epoch as the `archived_at`
    /// column takes it: RFC 3339 in UTC.
    #[must_use]
    fn archived_at(unix_seconds: i64) -> String {
        crate::timestamp::rfc3339(unix_seconds)
    }

    /// Connect and log in, presenting `identity`.
    ///
    /// # Errors
    /// Where the server could not be reached or refused the login.
    fn connect(
        server: &Server,
        identity: &Self::Identity,
    ) -> Result<Self::Connection, ArchiveError>;

    /// Connect to read what is kept already, creating nothing: as
    /// [`Database::connect`] for a server; a file-based engine opens only a
    /// file that is there.
    ///
    /// # Errors
    /// As [`Database::connect`], or there is no such file.
    fn connect_kept(
        server: &Server,
        identity: &Self::Identity,
    ) -> Result<Self::Connection, ArchiveError> {
        Self::connect(server, identity)
    }
    /// Run a SELECT, or a statement that answers rows, and answer them.
    ///
    /// # Errors
    /// Where the server refused the statement or went away.
    fn select(connection: &mut Self::Connection, sql: &str) -> Result<Vec<Row>, ArchiveError>;
    /// Run [`insert_sql`]'s statement and answer the new row's id: by
    /// default the first cell it answers, as `RETURNING` and `OUTPUT`
    /// have it; a server that answers an INSERT with a count asks after.
    ///
    /// # Errors
    /// Where the server refused the statement or went away.
    fn insert(
        connection: &mut Self::Connection,
        sql: &str,
    ) -> Result<Option<String>, ArchiveError> {
        Ok(first_cell(Self::select(connection, sql)?))
    }
    /// Say goodbye.
    ///
    /// # Errors
    /// Where the server had already gone.
    fn close(connection: Self::Connection) -> Result<(), ArchiveError>;
}

/// The first cell of the first row, where there is one and it is not NULL.
#[must_use]
pub fn first_cell(rows: Vec<Row>) -> Option<String> {
    rows.into_iter().next()?.into_iter().next().flatten()
}

/// The statement that stores `item` in `table` at `archived_at`, asking for
/// the new row's id where the dialect's INSERT can, written in `D`'s
/// dialect ([`insert_in`]).
#[must_use]
pub fn insert_sql<D: Database>(table: &str, item: &ArchiveItem, archived_at: &str) -> String {
    insert_in(&D::DIALECT, table, item, archived_at)
}

/// The statement that stores `item` in `table` at `archived_at`, written in
/// `dialect`, asking for the new row's id where its INSERT can.
#[must_use]
pub fn insert_in(dialect: &Dialect, table: &str, item: &ArchiveItem, archived_at: &str) -> String {
    let returning = dialect.returning();
    format!(
        "INSERT INTO {} ({COLUMNS}){} VALUES ({}, {}, {}, {}, {}){}",
        dialect.quote_table(table),
        returning.before_values(ID),
        dialect.quote_text(&item.data_type),
        dialect.quote_text(&item.identifier),
        dialect.quote_bytes(&item.bytes),
        dialect.quote_text(&metadata::encode(&item.metadata)),
        dialect.quote_text(archived_at),
        returning.after_values(ID)
    )
}

/// The statement that finds the rows of `table` `item` may be kept in
/// already, written in `dialect`: a server whose text compares without case
/// answers more than the item's own.
#[must_use]
pub fn held_in(dialect: &Dialect, table: &str, item: &ArchiveItem) -> String {
    format!(
        "SELECT {ID} FROM {} WHERE data_type = {} AND identifier = {}",
        dialect.quote_table(table),
        dialect.quote_text(&item.data_type),
        dialect.quote_text(&item.identifier)
    )
}

/// The statement that brings row `id` of `table` back, the four columns in
/// the order [`item_from_row`] reads them.
#[must_use]
pub fn select_sql<D: Database>(table: &str, id: u64) -> String {
    format!(
        "SELECT data_type, identifier, {}, metadata FROM {} WHERE {ID} = {id}",
        D::DIALECT.binary_column("bytes"),
        D::DIALECT.quote_table(table)
    )
}

/// One row, the four columns in order, back into an item: each cell moved
/// into it, never copied.
///
/// # Errors
/// Where a column is missing or NULL, or the bytes column is not in the
/// dialect's binary form.
pub fn item_from_row<D: Database>(row: Row, at: &str) -> Result<ArchiveItem, ArchiveError> {
    let mut cells = row.into_iter();
    let mut column = |name: &str| {
        cells.next().flatten().ok_or_else(|| ArchiveError {
            message: format!("column {name} is missing or NULL in {at}"),
        })
    };
    let data_type = column("data_type")?;
    let identifier = column("identifier")?;
    let bytes = D::DIALECT
        .bytes_of(&column("bytes")?)
        .ok_or_else(|| ArchiveError {
            message: format!("column bytes in {at} is not in {}'s binary form", D::SCHEME),
        })?;
    let metadata = metadata::decode(&column("metadata")?);
    Ok(ArchiveItem {
        data_type,
        identifier,
        bytes,
        metadata,
    })
}

/// An archive that keeps items as rows of one table on one server, the
/// server's ways its [`Database`]'s.
#[derive(Debug)]
pub struct SqlArchive<D: Database> {
    server: Server,
    identity: D::Identity,
    /// What every receipt of this store shares, up to its table:
    /// `<scheme>://<server>/<database>/`, written once.
    prefix: String,
    table: Cow<'static, str>,
    dialect: PhantomData<fn() -> D>,
}

impl<D: Database> SqlArchive<D> {
    /// An archive writing to [`DEFAULT_TABLE`] in `database` at `address`,
    /// logging in as `user` and presenting nothing.
    #[must_use]
    pub fn new(
        address: impl Into<String>,
        database: impl Into<String>,
        user: impl Into<String>,
    ) -> Self {
        let server = Server {
            address: address.into(),
            database: database.into(),
            user: user.into(),
            timeout: None,
        };
        let prefix = format!("{}://{}/{}/", D::SCHEME, server.address, server.database);
        Self {
            server,
            identity: D::Identity::default(),
            prefix,
            table: Cow::Borrowed(DEFAULT_TABLE),
            dialect: PhantomData,
        }
    }

    /// Each login presents `identity`.
    #[must_use]
    pub fn presenting(mut self, identity: impl Into<D::Identity>) -> Self {
        self.identity = identity.into();
        self
    }

    /// The table to write to, `audit.archive` say.
    #[must_use]
    pub fn with_table(mut self, table: impl Into<String>) -> Self {
        self.table = Cow::Owned(table.into());
        self
    }

    /// Give up on a server that stops mid-message.
    #[must_use]
    pub const fn timing_out_after(mut self, timeout: Duration) -> Self {
        self.server.timeout = Some(timeout);
        self
    }

    fn location(&self, id: &str) -> String {
        format!("{}{}?id={id}", self.prefix, self.table)
    }

    /// The receipt of the row `id`.
    fn receipt(&self, id: &str) -> ArchiveReceipt {
        ArchiveReceipt {
            location: self.location(id),
            checksum: None,
        }
    }

    /// The receipt of the row `item` is kept in already, where it is.
    ///
    /// # Errors
    /// The server refused, or the row holds other bytes: an archived item is
    /// never written over.
    fn held(
        &self,
        connection: &mut D::Connection,
        dialect: &Dialect,
        item: &ArchiveItem,
    ) -> Result<Option<ArchiveReceipt>, ArchiveError> {
        for row in D::select(connection, &held_in(dialect, &self.table, item))? {
            let receipt = self.receipt(&first_cell(vec![row]).unwrap_or_default());
            let (table, id) = location::table_row(D::SCHEME, &receipt.location)?;
            let kept = D::select(connection, &select_sql::<D>(table, id))?;
            let Some(kept) = kept.into_iter().next() else {
                continue;
            };
            let kept = item_from_row::<D>(kept, &receipt.location)?;
            if (&kept.data_type, &kept.identifier) != (&item.data_type, &item.identifier) {
                continue;
            }
            let (asked, there) = (sha256_hex(&item.bytes), sha256_hex(&kept.bytes));
            Claim::on(item, &asked).against(&Claim::on(&kept, &there), &receipt.location)?;
            return Ok(Some(receipt));
        }
        Ok(None)
    }
}

/// The goodbye, on which nothing hangs: the row is kept or read already,
/// and a server gone by now changes neither.
fn goodbye<D: Database>(connection: D::Connection) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the statement was answered; a goodbye that fails takes nothing back"
    )]
    let _ = D::close(connection);
}

impl<D: Database> ArchiveStore for SqlArchive<D> {
    /// The statements written in the dialect the session reads
    /// ([`Database::dialect`]).
    fn archive(&self, item: ArchiveItem) -> Result<ArchiveReceipt, ArchiveError> {
        let archived_at = D::archived_at(SystemClock.unix_seconds());
        let mut connection = D::connect(&self.server, &self.identity)?;
        D::prepare(&mut connection, &self.table)?;
        let dialect = D::dialect(&connection);
        if let Some(receipt) = self.held(&mut connection, &dialect, &item)? {
            goodbye::<D>(connection);
            return Ok(receipt);
        }
        let sql = insert_in(&dialect, &self.table, &item, &archived_at);
        match D::insert(&mut connection, &sql) {
            Ok(id) => {
                goodbye::<D>(connection);
                let id = id.ok_or_else(|| ArchiveError {
                    message: format!("the insert into {} returned no id", self.table),
                })?;
                Ok(self.receipt(&id))
            }
            // Another archive may have kept the item meanwhile; where none
            // has, the INSERT's refusal is the answer.
            Err(refused) => match self.held(&mut connection, &dialect, &item) {
                Ok(Some(receipt)) => Ok(receipt),
                _ => Err(refused),
            },
        }
    }

    fn restore(&self, receipt: &ArchiveReceipt) -> Result<ArchiveItem, ArchiveError> {
        let (table, id) = location::table_row(D::SCHEME, &receipt.location)?;
        if !receipt.location.starts_with(self.prefix.as_str()) {
            return Err(ArchiveError {
                message: format!("{} is not a receipt of {}", receipt.location, self.prefix),
            });
        }
        let mut connection = D::connect_kept(&self.server, &self.identity)?;
        let rows = D::select(&mut connection, &select_sql::<D>(table, id))?;
        goodbye::<D>(connection);
        let first = rows.into_iter().next().ok_or_else(|| ArchiveError {
            message: format!("no row at {}", receipt.location),
        })?;
        item_from_row::<D>(first, &receipt.location)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::item;
    use std::assert_matches;
    use std::cell::RefCell;

    thread_local! {
        /// Every statement the test server was sent, in order.
        static SENT: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        /// The bytes in hex of the row 7 the test server holds, where it does.
        static HELD: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    /// A server that speaks `PostgreSQL`'s SQL, returns id 41 from an
    /// INSERT and the fixture row from any SELECT but one of table `gone`.
    /// It is gone by the goodbye; an INSERT into `raced` is refused, another
    /// archive having kept row 7 meanwhile.
    struct Plain;

    impl Database for Plain {
        const SCHEME: &'static str = "plain";
        const DIALECT: Dialect = sql::POSTGRESQL;
        type Connection = ();
        type Identity = &'static str;

        fn connect(_: &Server, identity: &&str) -> Result<(), ArchiveError> {
            if *identity == "wrong" {
                return Err(ArchiveError::caused_by("refused"));
            }
            Ok(())
        }
        fn select((): &mut (), sql: &str) -> Result<Vec<Row>, ArchiveError> {
            SENT.with_borrow_mut(|sent| sent.push(sql.to_string()));
            let mut held = item("json#1");
            let there = HELD.with_borrow(Clone::clone);
            if sql.starts_with("INSERT INTO \"raced\"") {
                HELD.set(Some(codec::hex::encode(&held.bytes)));
                return Err(ArchiveError::caused_by("a duplicate key"));
            }
            if sql.starts_with("SELECT id ") {
                let row = there.map(|_| vec![Some("7".to_string())]);
                return Ok(row.into_iter().collect());
            }
            if let Some(bytes) = there {
                held.bytes = codec::hex::decode(&bytes).map_err(ArchiveError::caused_by)?;
            }
            Ok(if sql.starts_with("INSERT") {
                vec![vec![Some("41".to_string())]]
            } else if sql.contains("\"gone\"") {
                Vec::new()
            } else {
                vec![vec![
                    Some(held.data_type),
                    Some(held.identifier),
                    Some(format!("\\x{}", codec::hex::encode(&held.bytes))),
                    Some(metadata::encode(&held.metadata)),
                ]]
            })
        }
        fn close((): ()) -> Result<(), ArchiveError> {
            Err(ArchiveError::caused_by("gone by the goodbye"))
        }
    }

    #[test]
    fn an_item_kept_already_answers_its_row_and_other_bytes_are_refused() {
        let store = SqlArchive::<Plain>::new("h", "d", "u");
        let raced = SqlArchive::<Plain>::new("h", "d", "u").with_table("raced");
        let receipt = raced.archive(item("json#1")).expect("the other's row");
        assert_eq!(receipt.location, "plain://h/d/raced?id=7");
        let again = store.archive(item("json#1")).expect("kept already");
        assert_eq!(again.location, "plain://h/d/archive?id=7");
        let inserted = SENT.with_borrow(|sent| {
            let insert = |sql: &&String| sql.starts_with("INSERT");
            sent.iter().filter(insert).count()
        });
        assert_eq!(inserted, 1, "the refused one, and no second row");
        let other = ArchiveItem {
            bytes: b"other".to_vec(),
            ..item("json#1")
        };
        let refused = store.archive(other).expect_err("other bytes");
        assert!(refused.message.contains("never written over"), "{refused}");
    }

    #[test]
    fn a_row_a_server_finds_without_case_is_not_the_item() {
        HELD.set(Some(String::new()));
        let store = SqlArchive::<Plain>::new("h", "d", "u");
        let receipt = store.archive(item("JSON#1")).expect("its own row");
        assert_eq!(receipt.location, "plain://h/d/archive?id=41");
    }

    #[test]
    fn the_statements_are_the_dialects_and_the_table_is_quoted_by_segment() {
        let sql = insert_sql::<Plain>("Archive", &item("a"), "then");
        assert_eq!(
            sql,
            "INSERT INTO \"Archive\" (data_type, identifier, bytes, metadata, archived_at) \
             VALUES ('json', 'a', '\\x7b226b657074223a747275657d', \
             'source\u{1f}system-test', 'then') \
             RETURNING id"
        );
        assert_eq!(
            select_sql::<Plain>("Archive", 41),
            "SELECT data_type, identifier, bytes, metadata FROM \"Archive\" WHERE id = 41"
        );
    }

    #[test]
    fn an_item_is_one_insert_and_its_receipt_restores_it() {
        let store =
            SqlArchive::<Plain>::new("host:1", "orders", "xmip").with_table("audit.archive");
        let receipt = store.archive(item("json#1")).expect("archive");
        assert_eq!(
            receipt.location,
            "plain://host:1/orders/audit.archive?id=41"
        );
        assert_eq!(receipt.checksum, None);
        assert_eq!(store.restore(&receipt).expect("restore"), item("json#1"));
        let sent = SENT.with_borrow(Vec::clone);
        assert_eq!(sent.len(), 3);
        assert_eq!(
            sent[0],
            "SELECT id FROM \"audit\".\"archive\" WHERE data_type = 'json' AND identifier = 'json#1'"
        );
        assert!(sent[1].starts_with("INSERT INTO \"audit\".\"archive\" "));
        assert_eq!(
            sent[2],
            "SELECT data_type, identifier, bytes, metadata FROM \"audit\".\"archive\" WHERE id = 41"
        );
    }

    #[test]
    fn a_refused_login_a_foreign_receipt_and_a_missing_row_are_errors() {
        let store = SqlArchive::<Plain>::new("h", "d", "u").presenting("wrong");
        assert_matches!(store.archive(item("x")), Err(_));
        let store = SqlArchive::<Plain>::new("h", "d", "u");
        for location in ["aws-s3://b/k", "plain://h/d/archive", "plain://h/d?id=1"] {
            let receipt = ArchiveReceipt {
                location: location.to_string(),
                checksum: None,
            };
            let failure = store.restore(&receipt).expect_err(location);
            assert!(failure.message.contains("is not plain://"), "{failure}");
        }
        let receipt = ArchiveReceipt {
            location: "plain://h/d/gone?id=1".to_string(),
            checksum: None,
        };
        let failure = store.restore(&receipt).expect_err("no row");
        assert_eq!(failure.message, "no row at plain://h/d/gone?id=1");
        for location in ["plain://other/d/archive?id=1", "plain://h/e/archive?id=1"] {
            let receipt = ArchiveReceipt {
                location: location.to_string(),
                checksum: None,
            };
            let failure = store.restore(&receipt).expect_err(location);
            assert_eq!(
                failure.message,
                format!("{location} is not a receipt of plain://h/d/")
            );
        }
    }

    #[test]
    fn a_row_is_the_item_again_and_a_short_or_null_row_is_refused() {
        let pairs = vec![("source".to_string(), "system-test".to_string())];
        let row = vec![
            Some("json".to_string()),
            Some("it's #1".to_string()),
            Some("\\x706c61696e".to_string()),
            Some(metadata::encode(&pairs)),
        ];
        let restored = item_from_row::<Plain>(row, "here").expect("row");
        assert_eq!(restored.identifier, "it's #1");
        assert_eq!(restored.bytes, b"plain");
        assert_eq!(restored.metadata, pairs);
        let short = vec![Some("json".to_string())];
        let failure = item_from_row::<Plain>(short, "here").expect_err("missing");
        assert_eq!(
            failure.message,
            "column identifier is missing or NULL in here"
        );
        let null = vec![None, Some("x".to_string())];
        let failure = item_from_row::<Plain>(null, "here").expect_err("NULL");
        assert!(failure.message.contains("data_type"), "{failure}");
        assert_eq!(first_cell(Vec::new()), None);
        assert_eq!(first_cell(vec![vec![None]]), None);
    }
}
