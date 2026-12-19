use kera_template::Html;

use crate::templates::{order, receipt_mail};
use crate::Item;

fn items() -> Vec<Item> {
    vec![
        Item { name: "Tea <green>".to_string(), count: 2, cents: 350 },
        Item { name: "\"Cups\" & saucers".to_string(), count: 12, cents: 1205 },
    ]
}

#[test]
fn renders_html_with_every_value_escaped() {
    let page = order("Kim & <Lee>", &items(), Some(Html::trusted("<p>Thanks!</p>".to_string())));
    let expected = r#"<h1>Order for Kim &amp; &lt;Lee&gt;</h1>
<p>2 items.</p>
<ul>
  <li title="Tea &lt;green&gt;">2 × Tea &lt;green&gt;</li>
  <li title="&quot;Cups&quot; &amp; saucers" class="bulk">12 × &quot;Cups&quot; &amp; saucers</li>
</ul>
<p>Thanks!</p>
<script>
const total = `${count} items`;
</script>
"#;
    assert_eq!(page.as_str(), expected);
}

#[test]
fn takes_each_branch() {
    assert!(order("a", &[], None).as_str().contains("<p>Nothing yet.</p>\n<ul>\n</ul>\n\n<script>"));
    let one = vec![Item { name: "x".to_string(), count: 1, cents: 0 }];
    assert!(order("a", &one, None).as_str().contains("<p>One item.</p>"));
}

#[test]
fn renders_text_as_it_is() {
    let mail: String = receipt_mail("Kim & <Lee>", &items());
    assert_eq!(mail, "Dear Kim & <Lee>,\n- Tea <green>: 2 at 3.50\n- \"Cups\" & saucers: 12 at 12.05\n");
}
