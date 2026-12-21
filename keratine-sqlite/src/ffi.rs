//! The foreign functions of `c/keratine_sqlite.c`. A slice is passed as C's pointer and length.
//!
//! They are `safe` because the handles they take are only those that `SqliteOptions::open` and
//! `SqliteConnection::prepare` made and haven't closed: each handle is owned by one struct, which closes it in `Drop`.
//! A statement is owned by the connection that prepared it, in its cache or in the method that runs it, and the
//! connection finalizes the ones it keeps before it closes its own handle.

unsafe extern "C" {
    pub safe fn ksq_open(path: &[u8], code: &mut i32) -> usize;
    pub safe fn ksq_close(db: usize);
    pub safe fn ksq_busy_timeout(db: usize, milliseconds: i32) -> i32;
    pub safe fn ksq_extended_errcode(db: usize) -> i32;
    pub safe fn ksq_errmsg(db: usize, out: &mut [u8]) -> usize;
    pub safe fn ksq_changes(db: usize) -> i64;
    pub safe fn ksq_last_insert_rowid(db: usize) -> i64;
    pub safe fn ksq_txn_state(db: usize) -> i32;
    pub safe fn ksq_autocommit(db: usize) -> i32;

    pub safe fn ksq_prepare(db: usize, sql: &[u8], persistent: bool, consumed: &mut usize, code: &mut i32) -> usize;
    pub safe fn ksq_finalize(statement: usize) -> i32;
    pub safe fn ksq_step(statement: usize) -> i32;
    pub safe fn ksq_reset(statement: usize) -> i32;
    pub safe fn ksq_stmt_readonly(statement: usize) -> i32;
    pub safe fn ksq_stmt_reprepares(statement: usize) -> i32;

    pub safe fn ksq_bind_parameter_count(statement: usize) -> i32;
    pub safe fn ksq_bind_null(statement: usize, index: i32) -> i32;
    pub safe fn ksq_bind_int64(statement: usize, index: i32, value: i64) -> i32;
    pub safe fn ksq_bind_double(statement: usize, index: i32, value: f64) -> i32;
    pub safe fn ksq_bind_text(statement: usize, index: i32, text: &[u8]) -> i32;
    pub safe fn ksq_bind_blob(statement: usize, index: i32, bytes: &[u8]) -> i32;

    pub safe fn ksq_column_count(statement: usize) -> i32;
    pub safe fn ksq_column_name(statement: usize, column: i32, out: &mut [u8]) -> usize;
    pub safe fn ksq_column_type(statement: usize, column: i32) -> i32;
    pub safe fn ksq_column_int64(statement: usize, column: i32) -> i64;
    pub safe fn ksq_column_double(statement: usize, column: i32) -> f64;
    pub safe fn ksq_column_text(statement: usize, column: i32, out: &mut [u8]) -> usize;
    pub safe fn ksq_column_blob(statement: usize, column: i32, out: &mut [u8]) -> usize;
}
