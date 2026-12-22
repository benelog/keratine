use crate::{holds_no_statement, may_update, refused_key, returning_integer, returning_rowid, starts_with_keyword};

#[test]
fn a_keyword_is_found_after_spaces_and_comments() {
    for sql in [
        "INSERT INTO t",
        " \r\n\tinsert INTO t",
        "-- 사용자 추가\nINSERT INTO t",
        "/* 사용자 추가 */INSERT INTO t",
        "/**/ -- INSERT\n/* -- */ /* ' */ Insert INTO t",
        "INSERT/* */INTO t",
        "INSERT",
    ] {
        assert!(starts_with_keyword(sql, "INSERT"), "{}", sql);
    }
}

#[test]
fn another_word_is_not_the_keyword() {
    for sql in [
        "", " ", "-", "--", "/", "/*", "/*/", "/* *", "INSER", "INSERTED INTO t", "INSERT사", "사용자", "추가 INSERT", "-- INSERT", "/* INSERT",
        "/*/ INSERT", "- INSERT", "'INSERT'", "\"INSERT\" INTO t", "[INSERT]", ":INSERT", ";INSERT", "UPDATE t",
    ] {
        assert!(!starts_with_keyword(sql, "INSERT"), "{}", sql);
    }
}

#[test]
fn comments_and_semicolons_hold_no_statement() {
    for sql in ["", " ", ";", " ; ;\n", "-- 끝", "; -- 끝\n;", "/* a; */;/**/", "; /* 닫지 않음; SELECT 1", "--", "/*", "; -- a /*\n ; /* -- */"] {
        assert!(holds_no_statement(sql), "{}", sql);
    }
    for sql in ["SELECT 1", "; SELECT 1", "/* a */ SELECT 2", "-- a\n;사", "- -", "-", "/", "*/", "'-- a'", "\"\"", "/**/ /"] {
        assert!(!holds_no_statement(sql), "{}", sql);
    }
}

#[test]
fn an_upsert_returns_its_key_last() {
    let upsert = "INSERT INTO t (a) VALUES (?) ON CONFLICT (a) DO UPDATE SET b = 1";
    let key = "CASE typeof(\"id\") WHEN 'integer' THEN \"id\" ELSE abs(-9223372036854775808) END";
    let cases = [
        ("", " RETURNING {}"),
        (" ; ;\n", " RETURNING {} ; ;\n"),
        (" -- 끝", " RETURNING {} -- 끝"),
        (" -- RETURNING a", " RETURNING {} -- RETURNING a"),
        ("/* never closed", " RETURNING {}/* never closed"),
        (" returning a, '이름' ; -- 끝", " returning a, '이름', {} ; -- 끝"),
        (", c = 'returning'", ", c = 'returning' RETURNING {}"),
        (", c = :returning", ", c = :returning RETURNING {}"),
        (", c = \"닫지 않음", ", c = \"닫지 않음 RETURNING {}"),
    ];
    for (tail, expected) in cases {
        let sql = format!("{}{}", upsert, tail);
        assert!(may_update(&sql), "{}", sql);
        assert_eq!(returning_integer(&sql, "id"), format!("{}{}", upsert, expected.replace("{}", key)));
    }
    assert!(may_update("x do/* or */Update"));
}

#[test]
fn a_statement_that_updates_no_row_in_place_of_adding_one_is_left_alone() {
    for sql in [
        "",
        "INSERT INTO t (a) VALUES (?)",
        "INSERT INTO t (a) VALUES (?) RETURNING a",
        "INSERT INTO t (a) VALUES (?) ON CONFLICT (a) DO NOTHING",
        "INSERT INTO t (a) VALUES ('ON CONFLICT DO UPDATE') -- DO UPDATE",
        "/* DO UPDATE */ INSERT INTO \"DO UPDATE\" ([DO UPDATE], `DO UPDATE`) VALUES (:do, 'it''s DO UPDATE')",
        "INSERT INTO t (do) SELECT updated FROM u",
        "REPLACE INTO t (a) VALUES (?)",
    ] {
        assert!(!may_update(sql), "{}", sql);
    }
}

#[test]
fn an_insert_returns_its_rowid_or_an_integer_key() {
    assert_eq!(returning_rowid("INSERT INTO t VALUES (1); -- 끝"), "INSERT INTO t VALUES (1) RETURNING rowid, oid, _rowid_; -- 끝");
    assert_eq!(returning_rowid("INSERT INTO t VALUES (1) RETURNING a"), "INSERT INTO t VALUES (1) RETURNING a, rowid, oid, _rowid_");
    assert_eq!(
        returning_integer("INSERT INTO t VALUES (1) /* 끝", "a\"b"),
        "INSERT INTO t VALUES (1) RETURNING CASE typeof(\"a\"\"b\") WHEN 'integer' THEN \"a\"\"b\" ELSE abs(-9223372036854775808) END /* 끝"
    );
}

#[test]
fn a_refused_key_is_told_from_other_errors() {
    for message in ["integer overflow", "SQLite error: integer overflow", "no such column: \"code\""] {
        let said = refused_key(message, "code").unwrap();
        assert!(said.starts_with("no row was added or changed") && said.ends_with(message), "{}", said);
    }
    assert_eq!(refused_key("UNIQUE constraint failed: t.code", "code"), None);
}
