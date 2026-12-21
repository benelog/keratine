use crate::starts_with_keyword;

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
