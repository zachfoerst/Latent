use serde_json::Value;
use std::fs;
use std::process::Command;

#[test]
fn library_commands_persist_between_processes() {
    let root = std::env::temp_dir().join(format!(
        "latent-cli-library-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    let run = |args: &[&str]| {
        let result = Command::new(env!("CARGO_BIN_EXE_latent"))
            .current_dir(&root)
            .env("LATENT_DATA_DIR", root.join("data"))
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    let json = |args: &[&str]| serde_json::from_str::<Value>(&run(args)).unwrap();
    run(&["fixtures", "photos", "--count", "1"]);
    let original = fs::read_dir(root.join("photos"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let copy = root.join("photos/z-copy.dng");
    fs::copy(&original, &copy).unwrap();
    run(&["import", "photos", "--no-thumbs"]);
    assert!(run(&["duplicates"]).is_empty());
    run(&["import", "--allow-duplicates", "photos", "--no-thumbs"]);
    let group = json(&["duplicates", "--keep", "photos/z-copy.dng"]);
    assert_eq!(group.as_array().unwrap().len(), 2);
    let saved = json(&["duplicates"]);
    let keeper = saved
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["keeper"] == true)
        .unwrap();
    let photo = keeper["id"].as_str().unwrap();
    let collection = json(&[
        "collections",
        "create",
        "Copies",
        "--filter",
        r#"{"search_text":"z-copy"}"#,
        "--sort",
        "name",
    ]);
    let id = collection["id"].to_string();
    assert_eq!(json(&["collections", "show", &id])["id"], photo);
    run(&[
        "collections",
        "update",
        &id,
        "--name",
        "Starred",
        "--filter",
        r#"{"min_rating":4}"#,
    ]);
    assert_eq!(json(&["collections"])["name"], "Starred");
    assert_eq!(json(&["collections"])["sort"], "name");
    assert!(run(&["collections", "show", &id]).is_empty());
    run(&["collections", "delete", &id]);
    assert!(run(&["collections"]).is_empty());
    fs::rename(&copy, root.join("moved.dng")).unwrap();
    assert_eq!(json(&["relink", "--missing"])["id"], photo);
    let result = json(&["relink", photo, "moved.dng"]);
    assert_eq!(result["name"], "moved.dng");
    assert_eq!(result["online"], true);
    assert!(run(&["relink", "--missing"]).is_empty());
    assert_eq!(
        fs::read(original).unwrap(),
        fs::read(root.join("moved.dng")).unwrap()
    );
    fs::remove_dir_all(root).unwrap();
}
