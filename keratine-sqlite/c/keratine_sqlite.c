/*
 * The C side of keratine_sqlite: a thin layer over SQLite's API.
 *
 * Handles cross to Rattle as integers, and text crosses as (pointer, length) pairs that Rattle passes for its slices,
 * so the Rattle side holds no raw pointer and reads no foreign memory. Each function does one SQLite call or two.
 */
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "sqlite3.h"

static size_t copy_out(const void *source, size_t length, uint8_t *out, size_t capacity) {
    size_t count = length < capacity ? length : capacity;
    if (count > 0 && source != NULL && out != NULL) {
        memcpy(out, source, count);
    }
    return length;
}

/* Opens a database. The handle may be non-zero even on failure, so that the caller can read the message; it then
 * closes it. */
uintptr_t ksq_open(const uint8_t *path, size_t path_length, int32_t *code) {
    char *terminated = malloc(path_length + 1);
    if (terminated == NULL) {
        *code = SQLITE_NOMEM;
        return 0;
    }
    if (path_length > 0) {
        memcpy(terminated, path, path_length);
    }
    terminated[path_length] = '\0';
    sqlite3 *db = NULL;
    int flags = SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_URI | SQLITE_OPEN_NOMUTEX;
    *code = sqlite3_open_v2(terminated, &db, flags, NULL);
    free(terminated);
    if (db != NULL) {
        sqlite3_extended_result_codes(db, 1);
    }
    return (uintptr_t)db;
}

void ksq_close(uintptr_t db) {
    sqlite3_close_v2((sqlite3 *)db);
}

int32_t ksq_busy_timeout(uintptr_t db, int32_t milliseconds) {
    return sqlite3_busy_timeout((sqlite3 *)db, milliseconds);
}

int32_t ksq_extended_errcode(uintptr_t db) {
    return sqlite3_extended_errcode((sqlite3 *)db);
}

/* Copies the latest error message and returns its full length. */
size_t ksq_errmsg(uintptr_t db, uint8_t *out, size_t capacity) {
    const char *message = sqlite3_errmsg((sqlite3 *)db);
    return copy_out(message, strlen(message), out, capacity);
}

int64_t ksq_changes(uintptr_t db) {
    return sqlite3_changes64((sqlite3 *)db);
}

int64_t ksq_last_insert_rowid(uintptr_t db) {
    return sqlite3_last_insert_rowid((sqlite3 *)db);
}

/* What transaction the connection holds: SQLITE_TXN_NONE (0), SQLITE_TXN_READ (1) or SQLITE_TXN_WRITE (2), over all
 * its schemas. */
int32_t ksq_txn_state(uintptr_t db) {
    return sqlite3_txn_state((sqlite3 *)db, NULL);
}

/* 0 while a transaction is open, whatever it has read or written, and otherwise not 0. */
int32_t ksq_autocommit(uintptr_t db) {
    return sqlite3_get_autocommit((sqlite3 *)db);
}

/* Prepares the first statement of sql. `consumed` is how many bytes it took, so that the caller can go on to the
 * next. The statement is 0 for text with no statement in it, such as a comment. `persistent` says that the caller
 * keeps the statement for many uses, so that SQLite takes its memory from the heap rather than the connection's
 * lookaside, which is for statements finalized soon. */
uintptr_t ksq_prepare(uintptr_t db, const uint8_t *sql, size_t sql_length, bool persistent, size_t *consumed,
                      int32_t *code) {
    *consumed = 0;
    if (sql_length > INT32_MAX) {
        *code = SQLITE_TOOBIG;
        return 0;
    }
    sqlite3_stmt *statement = NULL;
    const char *tail = NULL;
    const char *start = sql_length > 0 ? (const char *)sql : "";
    unsigned int flags = persistent ? SQLITE_PREPARE_PERSISTENT : 0;
    *code = sqlite3_prepare_v3((sqlite3 *)db, start, (int)sql_length, flags, &statement, &tail);
    if (tail != NULL) {
        *consumed = (size_t)(tail - start);
    }
    return (uintptr_t)statement;
}

int32_t ksq_finalize(uintptr_t statement) {
    return sqlite3_finalize((sqlite3_stmt *)statement);
}

int32_t ksq_step(uintptr_t statement) {
    return sqlite3_step((sqlite3_stmt *)statement);
}

/* Non-zero if the statement makes no change to the database file itself: true of SELECT and of BEGIN, COMMIT and
 * ROLLBACK, false of INSERT, UPDATE, DELETE, DDL and BEGIN IMMEDIATE. */
int32_t ksq_stmt_readonly(uintptr_t statement) {
    return sqlite3_stmt_readonly((sqlite3_stmt *)statement);
}

/* How many times sqlite3_step has prepared the statement again by itself, after the schema that it was made under
 * changed (SQLITE_SCHEMA), which may have changed its columns. */
int32_t ksq_stmt_reprepares(uintptr_t statement) {
    return sqlite3_stmt_status((sqlite3_stmt *)statement, SQLITE_STMTSTATUS_REPREPARE, 0);
}

/* Readies a statement for its next run: ends the run it was in, which lets go of any read of the database that it
 * held, and unbinds its parameters, which frees the copies of text and blobs that it held. It returns what
 * sqlite3_reset does, which repeats the error of the run's last step, if it failed. */
int32_t ksq_reset(uintptr_t statement) {
    int32_t code = sqlite3_reset((sqlite3_stmt *)statement);
    sqlite3_clear_bindings((sqlite3_stmt *)statement);
    return code;
}

int32_t ksq_bind_parameter_count(uintptr_t statement) {
    return sqlite3_bind_parameter_count((sqlite3_stmt *)statement);
}

int32_t ksq_bind_null(uintptr_t statement, int32_t index) {
    return sqlite3_bind_null((sqlite3_stmt *)statement, index);
}

int32_t ksq_bind_int64(uintptr_t statement, int32_t index, int64_t value) {
    return sqlite3_bind_int64((sqlite3_stmt *)statement, index, value);
}

int32_t ksq_bind_double(uintptr_t statement, int32_t index, double value) {
    return sqlite3_bind_double((sqlite3_stmt *)statement, index, value);
}

/* An empty slice may come as a null pointer, which SQLite would bind as NULL, so it binds "" instead. */
int32_t ksq_bind_text(uintptr_t statement, int32_t index, const uint8_t *text, size_t length) {
    const char *start = length > 0 ? (const char *)text : "";
    return sqlite3_bind_text64((sqlite3_stmt *)statement, index, start, length, SQLITE_TRANSIENT, SQLITE_UTF8);
}

int32_t ksq_bind_blob(uintptr_t statement, int32_t index, const uint8_t *bytes, size_t length) {
    if (length == 0) {
        return sqlite3_bind_zeroblob((sqlite3_stmt *)statement, index, 0);
    }
    return sqlite3_bind_blob64((sqlite3_stmt *)statement, index, bytes, length, SQLITE_TRANSIENT);
}

int32_t ksq_column_count(uintptr_t statement) {
    return sqlite3_column_count((sqlite3_stmt *)statement);
}

/* Copies a column's name and returns its full length. */
size_t ksq_column_name(uintptr_t statement, int32_t column, uint8_t *out, size_t capacity) {
    const char *name = sqlite3_column_name((sqlite3_stmt *)statement, column);
    if (name == NULL) {
        return 0;
    }
    return copy_out(name, strlen(name), out, capacity);
}

int32_t ksq_column_type(uintptr_t statement, int32_t column) {
    return sqlite3_column_type((sqlite3_stmt *)statement, column);
}

int64_t ksq_column_int64(uintptr_t statement, int32_t column) {
    return sqlite3_column_int64((sqlite3_stmt *)statement, column);
}

double ksq_column_double(uintptr_t statement, int32_t column) {
    return sqlite3_column_double((sqlite3_stmt *)statement, column);
}

/* Copies a TEXT column as UTF-8 and returns its full length; a call with no room just measures it. */
size_t ksq_column_text(uintptr_t statement, int32_t column, uint8_t *out, size_t capacity) {
    const unsigned char *text = sqlite3_column_text((sqlite3_stmt *)statement, column);
    int length = sqlite3_column_bytes((sqlite3_stmt *)statement, column);
    return copy_out(text, length < 0 ? 0 : (size_t)length, out, capacity);
}

/* Copies a BLOB column and returns its full length; a call with no room just measures it. */
size_t ksq_column_blob(uintptr_t statement, int32_t column, uint8_t *out, size_t capacity) {
    const void *bytes = sqlite3_column_blob((sqlite3_stmt *)statement, column);
    int length = sqlite3_column_bytes((sqlite3_stmt *)statement, column);
    return copy_out(bytes, length < 0 ? 0 : (size_t)length, out, capacity);
}
