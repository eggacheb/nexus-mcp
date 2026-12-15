use crate::tools::formatting::{display_rel_path, validate_tool_path_input};

#[test]
fn display_rel_path_handles_unicode_case_folding_and_drive_inputs() {
    assert_eq!(
        display_rel_path("D:/İстанбул/Repo", "d:/i\u{307}станбул/repo/src/main.rs"),
        "src/main.rs"
    );
    assert_eq!(display_rel_path("D:/Github/nexus-mcp", "d:/github/nexus-mcp"), ".");
    assert!(validate_tool_path_input("").is_err());
    assert!(validate_tool_path_input("C:relative/file.txt").is_err());
    assert_eq!(validate_tool_path_input("D:").unwrap(), "D:/");
    assert_eq!(
        validate_tool_path_input(r"\\?\D:\Github\nexus-mcp").unwrap(),
        r"D:\Github\nexus-mcp"
    );
}
