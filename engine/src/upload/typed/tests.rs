use super::command_argument;

#[test]
fn the_upload_command() {
    assert_eq!(command_argument("/upload ~/a b.txt"), Some("~/a b.txt"));
    assert_eq!(command_argument("/file  /tmp/x"), Some("/tmp/x"));
    assert_eq!(command_argument("/upload"), Some(""));
    assert_eq!(command_argument("/upload "), Some(""));
    assert_eq!(command_argument("/uploads x"), None);
    assert_eq!(command_argument("/files"), None);
    assert_eq!(command_argument("//upload x"), None);
    assert_eq!(command_argument("upload x"), None);
    // With a message below it, it is a text to be kept.
    assert_eq!(command_argument("/upload x\n\nhello"), None);
    assert_eq!(command_argument("/upload x\n\n"), Some("x\n\n"));
    assert_eq!(command_argument("/me uploads"), None);
}
