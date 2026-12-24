use keratine::Json;
use keratine_test::TestClient;

use crate::routes::{self, Greeter};

#[test]
fn greets_by_name() {
    let app = routes::build(Greeter { greeting: "Hello".to_string() });
    let mut client = TestClient::new(&app);
    let greeted = client.post_json("/greetings", &Json::object().with("name", "Keratine"));
    greeted.assert_status(200);
    assert_eq!(greeted.json().str_field("message").unwrap(), "Hello, Keratine");
    client.post_json("/greetings", &Json::object()).assert_status(400);
}
