use std::fs;

use serde_json::json;

use crate::log::read;

#[test]
fn the_tail_is_cut_as_python_slices() {
    let temp = tempfile::tempdir().unwrap();
    assert_eq!(read(temp.path(), "", 5), json!({ "lines": [], "total": 0 }));

    fs::create_dir(temp.path().join("logs")).unwrap();
    let text = "1 anime  \n2 movies\r\n3 anime\n4\n5 anime";
    fs::write(temp.path().join("logs/mediatree.log"), text).unwrap();
    let lines = |media_root: &str, lines| read(temp.path(), media_root, lines)["lines"].clone();
    assert_eq!(read(temp.path(), "", 100)["total"], 5);
    assert_eq!(lines("", 2), json!(["4", "5 anime"]));
    assert_eq!(lines("", 0).as_array().unwrap().len(), 5);
    assert_eq!(lines("", -3), json!(["4", "5 anime"]));
    assert_eq!(lines("", -9), json!([]));
    assert_eq!(lines("/media/anime/", 2), json!(["3 anime", "5 anime"]));
    assert_eq!(lines("/media/movies", 100), json!(["2 movies"]));
    assert_eq!(lines("/media/other", 100), json!([]));
}

#[test]
fn an_unreadable_log_is_reported() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("logs/mediatree.log")).unwrap();
    let answer = read(temp.path(), "", 5);
    assert_eq!(answer["error"], "Failed to read scan log");
}
