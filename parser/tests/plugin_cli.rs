use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{
    SystemTime,
    UNIX_EPOCH,
};

#[test]
#[ignore = "Build workspace cdylibs first: cargo build --workspace"]
fn explicit_abstract_schema_config_collects_metadata_without_initialization() {
    let directory = std::env::temp_dir().join(format!(
        "xenomorph-schema-cli-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&directory).unwrap();
    let libraries = Path::new(env!("CARGO_BIN_EXE_xeno")).parent().unwrap();
    let config = directory.join("xenomorph.toml");
    fs::write(&config, format!(
        "abstract = true\n[plugins]\npath = {}\nplugins = [\"xenomorph_typescript\", \"xenomorph_test_plugin\"]\n",
        serde_json::to_string(libraries.to_str().unwrap()).unwrap(),
    )).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_xeno"))
        .args(["schema", "--config"])
        .arg(&config)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let schema: serde_json::Value = serde_json::from_slice(
        &fs::read(directory.join(".xenomorph").join("xenomorph.schema.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        schema["properties"]["plugins"]["properties"]["typescript"]["type"],
        "object"
    );
    assert!(
        !directory.join("events").exists(),
        "Schema discovery initialized a runtime plugin"
    );
    fs::remove_dir_all(&directory).unwrap();
}

#[test]
#[ignore = "Build workspace cdylibs first: cargo build --workspace"]
fn default_plugin_location_loads_beside_executable_from_another_directory() {
    let directory = std::env::temp_dir().join(format!(
        "xenomorph-default-plugin-cli-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&directory).unwrap();
    let config = directory.join("xenomorph.toml");
    for path in ["", "path = ''\n"] {
        fs::write(
            &config,
            format!(
                "abstract = true\n[plugins]\n{path}plugins = ['xenomorph_typescript', 'xenomorph_test_plugin']\n"
            ),
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_xeno"))
            .args(["schema", "--config"])
            .arg(&config)
            .current_dir(&directory)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let schema: serde_json::Value = serde_json::from_slice(
            &fs::read(directory.join(".xenomorph").join("xenomorph.schema.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            schema["properties"]["plugins"]["properties"]["typescript"]["type"],
            "object"
        );
        assert!(!directory.join("events").exists());
        fs::remove_dir_all(directory.join(".xenomorph")).unwrap();
    }
    fs::remove_dir_all(directory).unwrap();
}

#[test]
#[ignore = "Build workspace cdylibs first: cargo build --workspace"]
fn file_type_requires_config_and_blocks_output_without_it() {
    let directory = std::env::temp_dir().join(format!(
        "xenomorph-file-cli-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ));
    fs::create_dir(&directory).unwrap();
    let libraries = Path::new(env!("CARGO_BIN_EXE_xeno")).parent().unwrap();
    let config_path = directory.join("xenomorph.toml");
    let source = "pub type Upload = file; pub type Request = { upload: Upload, optional: ?file, uploads: file[] };";
    fs::write(directory.join("index.xen"), source).unwrap();
    for (plugin, settings, expected, guidance) in [
        (
            "java",
            "file_type = 'java.io.InputStream'",
            "Request.java",
            "[plugins.java]",
        ),
        (
            "pydantic",
            "file_type = { module = 'pydantic', name = 'Base64Bytes' }",
            "index.py",
            "[plugins.pydantic.file_type]",
        ),
    ] {
        let config = format!(
            "[parser]\nentry = 'index'\n[plugins]\npath = {}\nplugins = ['xenomorph_{plugin}']\n[plugins.{plugin}]\n",
            serde_json::to_string(libraries.to_str().unwrap()).unwrap(),
        );
        fs::write(&config_path, &config).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_xeno"))
            .arg("generate")
            .current_dir(&directory)
            .output()
            .unwrap();
        let diagnostics = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!output.status.success(), "{diagnostics}");
        assert!(diagnostics.contains(guidance), "{diagnostics}");
        assert!(
            !directory.join(expected).exists(),
            "missing mapping wrote {expected}"
        );
        // Graph loading uses the same analyzer capability as the LSP.
        let output = Command::new(env!("CARGO_BIN_EXE_xeno"))
            .args(["graph", "--json"])
            .current_dir(&directory)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(guidance),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!directory.join(expected).exists());
        fs::write(&config_path, format!("{config}file_type = 42\n")).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_xeno"))
            .arg("generate")
            .current_dir(&directory)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            !directory.join(expected).exists(),
            "invalid mapping wrote {expected}"
        );
        fs::write(&config_path, format!("{config}{settings}\n")).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_xeno"))
            .arg("generate")
            .current_dir(&directory)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(directory.join(expected).exists());
        let output = Command::new(env!("CARGO_BIN_EXE_xeno"))
            .args(["graph", "--json"])
            .current_dir(&directory)
            .output()
            .unwrap();
        let graph: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(graph["modules"][0]["diagnostics"]["errors"], 0, "{graph}");
    }
    fs::remove_dir_all(directory).unwrap();
}

#[test]
#[ignore = "Build workspace cdylibs first: cargo build --workspace"]
fn override_output_folder_controls_target_cleanup_across_plugins() {
    let directory = std::env::temp_dir().join(format!(
        "xenomorph-override-output-cli-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ));
    fs::create_dir(&directory).unwrap();
    let libraries = Path::new(env!("CARGO_BIN_EXE_xeno")).parent().unwrap();
    let config_path = directory.join("xenomorph.toml");

    fs::write(
        directory.join("shared.xen"),
        "pub type Shared = { id: string };\n",
    )
    .unwrap();
    fs::write(
        directory.join("index.xen"),
        "import shared::Shared;\npub type Root = { item: Shared };\n",
    )
    .unwrap();

    for override_output in [false, true] {
        for dir_name in ["out_ts", "out_json", "out_py", "out_java"] {
            let stale_dir = directory.join(dir_name).join("stale_dir");
            fs::create_dir_all(&stale_dir).unwrap();
            fs::write(stale_dir.join("stale.txt"), "stale").unwrap();
        }

        let config = format!(
            "[parser]\nentry = 'index'\n[plugins]\npath = {}\nplugins = ['xenomorph_typescript', 'xenomorph_json_schema', 'xenomorph_pydantic', 'xenomorph_java']\n\
             [plugins.typescript]\noutput = 'out_ts'\noverride_output_folder = {override_output}\n\
             [plugins.json_schema]\noutput = 'out_json'\noverride_output_folder = {override_output}\n\
             [plugins.pydantic]\noutput = 'out_py'\noverride_output_folder = {override_output}\n\
             [plugins.java]\noutput = 'out_java'\npackage = 'com.example'\noverride_output_folder = {override_output}\n",
            serde_json::to_string(libraries.to_str().unwrap()).unwrap(),
        );
        fs::write(&config_path, config).unwrap();

        let output = Command::new(env!("CARGO_BIN_EXE_xeno"))
            .arg("generate")
            .current_dir(&directory)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        assert!(directory.join("out_ts/index.ts").exists());
        assert!(directory.join("out_ts/shared.ts").exists());
        assert!(directory.join("out_json/index.schema.json").exists());
        assert!(directory.join("out_json/shared.schema.json").exists());
        assert!(directory.join("out_py/index.py").exists());
        assert!(directory.join("out_py/shared.py").exists());
        assert!(directory.join("out_java/com/example/Root.java").exists());
        assert!(directory.join("out_java/com/example/Shared.java").exists());

        for dir_name in ["out_ts", "out_json", "out_py", "out_java"] {
            assert_eq!(
                directory.join(dir_name).join("stale_dir/stale.txt").exists(),
                !override_output,
                "unexpected stale file state for {dir_name} when override_output_folder = {override_output}"
            );
        }
    }

    fs::remove_dir_all(directory).unwrap();
}
