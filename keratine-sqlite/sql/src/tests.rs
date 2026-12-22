use crate::{holds_no_statement, returning_integer, returning_rowid, starts_with_keyword, upsert_returning};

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
    let cases = [
        ("", " RETURNING \"id\""),
        (" ; ;\n", " RETURNING \"id\" ; ;\n"),
        (" -- 끝", " RETURNING \"id\" -- 끝"),
        (" -- RETURNING a", " RETURNING \"id\" -- RETURNING a"),
        ("/* never closed", " RETURNING \"id\"/* never closed"),
        (" returning a, '이름' ; -- 끝", " returning a, '이름', \"id\" ; -- 끝"),
        (", c = 'returning'", ", c = 'returning' RETURNING \"id\""),
        (", c = :returning", ", c = :returning RETURNING \"id\""),
        (", c = \"닫지 않음", ", c = \"닫지 않음 RETURNING \"id\""),
    ];
    for (tail, expected) in cases {
        assert_eq!(upsert_returning(&format!("{}{}", upsert, tail), "id"), Some(format!("{}{}", upsert, expected)));
    }
    assert_eq!(upsert_returning("x do/* or */Update", "a\"b").unwrap(), "x do/* or */Update RETURNING \"a\"\"b\"");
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
        assert_eq!(upsert_returning(sql, "id"), None, "{}", sql);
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
