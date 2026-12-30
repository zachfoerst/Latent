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

#[test]
fn highlight_flag_reaches_export_and_is_validated() {
    let root = std::env::temp_dir().join(format!("latent-cli-highlight-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir(&root).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_latent"))
            .current_dir(&root)
            .env("LATENT_DATA_DIR", root.join("data"))
            .args(args)
            .output()
            .unwrap()
    };
    let spec = latent_dng_fixture::FixtureSpec {
        width: 128,
        height: 96,
        pattern: latent_dng_fixture::Pattern::HueSweep { max: 16383 },
        white_level: 16383,
        as_shot_neutral: [0.5, 1.0, 0.6],
        ..Default::default()
    };
    fs::create_dir(root.join("photos")).unwrap();
    latent_dng_fixture::write_dng(&root.join("photos/a.dng"), &spec).unwrap();
    assert!(run(&["import", "photos"]).status.success());
    let export = |name: &str, extra: &[&str]| {
        let mut args = vec!["export", "photos/a.dng", "-o", name, "--strip-metadata"];
        args.extend(extra);
        let result = run(&args);
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        let mut bytes = fs::read(root.join(name)).unwrap();
        // Zero the embedded profile's creation time, which differs between runs.
        let at = bytes.windows(4).position(|w| w == b"acsp").expect("an ICC profile");
        bytes[at - 12..at].fill(0);
        bytes
    };
    let default = export("default.tif", &[]);
    assert_eq!(default, export("clip.tif", &["--highlight", "clip"]));
    assert_ne!(default, export("raw.tif", &["--highlight", "raw"]));
    for bad in [&["--highlight", "nope"][..], &["--highlight"][..]] {
        let mut args = vec!["export", "photos/a.dng", "-o", "bad.tif"];
        args.extend(bad);
        assert!(!run(&args).status.success(), "{bad:?} was accepted");
        assert!(!root.join("bad.tif").exists());
    }
    fs::remove_dir_all(root).unwrap();
}
