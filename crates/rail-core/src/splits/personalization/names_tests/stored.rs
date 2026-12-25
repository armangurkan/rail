//! The store keeps the places of the names of a question for each mail that teaches.

use super::super::noted_hash;
use super::*;

/// The answers of today's rules, three bits for each name. When a change of the rules changes one
/// of them, `RULES` in `names.rs` needs the next number, and both change here. Without it Rail
/// would compare the places of two different rules.
#[test]
fn another_rule_for_names_needs_another_number() {
    let text = "Read https://docs.example/kiln about café.example, 3.5 and order 77.";
    let newest = Letter {
        from: "jo.kim@c.example",
        to: "kiln.list@news.example",
        cc: "",
        text: ("Order 4412", text),
    };
    let mail = conversation(1, &[LETTER, newest]);
    let places = [
        "Kiln mail from studio@b.example or c.example",
        "Kiln mail of mailto:jo.kim@c.example;kiln.list@news.example",
        "Kiln mail of b.example, news.example, jo.kim, kiln.list, docs.example or e.example",
        "Kiln mail of café.example",
        "Kiln mail about https://docs.example/kiln",
        "Kiln orders 4412, 77, 12 and 3.5",
    ]
    .map(|asked| format!("{:o}", question(asked).seen_in(&mail)));
    assert_eq!(noted_hash("hash"), "hash:1");
    assert_eq!(places, ["11", "21", "54321", "5", "5", "1011"]);
}
