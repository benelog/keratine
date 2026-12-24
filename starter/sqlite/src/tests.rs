use keratine::Json;
use keratine_sqlite::SqliteOptions;
use keratine_test::TestClient;

use crate::notes::Notes;
use crate::routes;

#[test]
fn adds_and_lists_notes() {
    let app = routes::build(Notes::open(SqliteOptions::memory().pool(1)).unwrap());
    let mut client = TestClient::new(&app);
    client.post_json("/notes", &Json::object().with("text", "buy tea")).assert_status(201);
    client.post_json("/notes", &Json::object()).assert_status(400);
    assert_eq!(client.get("/notes").assert_status(200).text(), r#"[{"id":1,"text":"buy tea"}]"#);
}
