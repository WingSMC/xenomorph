use std::collections::HashSet;
use std::fs;
use std::hash::{
    DefaultHasher,
    Hash,
    Hasher,
};
use std::path::{
    Component,
    Path,
    PathBuf,
};
use std::sync::{
    Mutex,
    OnceLock,
};

use crate::TokenData;

static OVERRIDDEN_OUTPUT_FOLDERS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

/// Resets tracked overridden output folders so a new plugin generation session
/// can clear configured output directories again.
pub fn reset_prepared_output_folders() {
    if let Some(cleared) = OVERRIDDEN_OUTPUT_FOLDERS.get() {
        if let Ok(mut cleared) = cleared.lock() {
            cleared.clear();
        }
    }
}

/// Clears `target` at most once per generation session when `override_output_folder` is enabled.
/// Refuses to remove the workspace root, filesystem roots, or ancestor paths.
pub fn prepare_output_folder(
    workdir: &Path,
    output_dir: &Path,
    override_output_folder: bool,
) -> Result<PathBuf, String> {
    let target = normalize_output_path(&workdir.join(output_dir));
    if !override_output_folder {
        return Ok(target);
    }

    let normalized_workdir = normalize_output_path(workdir);
    if target == normalized_workdir || normalized_workdir.starts_with(&target) {
        return Err(format!(
            "Refusing to override unsafe output folder '{}': target must not be the workspace root or one of its ancestors",
            target.display()
        ));
    }

    let cleared = OVERRIDDEN_OUTPUT_FOLDERS.get_or_init(|| Mutex::new(HashSet::new()));
    let mut cleared = cleared
        .lock()
        .map_err(|_| "Output folder state lock is poisoned".to_string())?;
    if cleared.contains(&target) {
        return Ok(target);
    }

    if target.exists() {
        let metadata = fs::symlink_metadata(&target).map_err(|error| {
            format!(
                "Failed to inspect output folder '{}': {error}",
                target.display()
            )
        })?;
        if metadata.is_dir() {
            fs::remove_dir_all(&target).map_err(|error| {
                format!(
                    "Failed to clear output folder '{}': {error}",
                    target.display()
                )
            })?;
        } else {
            return Err(format!(
                "Refusing to override '{}': path exists and is not a directory",
                target.display()
            ));
        }
    }

    fs::create_dir_all(&target).map_err(|error| {
        format!(
            "Failed to create output folder '{}': {error}",
            target.display()
        )
    })?;
    cleared.insert(target.clone());
    Ok(target)
}

fn normalize_output_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match normalized.components().next_back() {
                Some(Component::Normal(_)) => {
                    normalized.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => normalized.push(component.as_os_str()),
            },
            _ => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

/// Removes the comment boundaries '/**' and '*/', strips the conventional
/// leading ` * ` from continuation lines and trims surrounding blank space.
pub fn extract_documentation(token: &TokenData, source: &str) -> String {
    let text = token.text(source);
    let inner = &text[3..text.len() - 2];
    let lines: Vec<&str> = inner
        .lines()
        .map(|line| {
            let trimmed = line.trim_start();
            match trimmed.strip_prefix('*') {
                Some(rest) => rest.strip_prefix(' ').unwrap_or(rest),
                None => trimmed,
            }
            .trim_end()
        })
        .collect();
    lines.join("\n").trim().to_string()
}

pub fn calculate_hash<T: Hash>(t: &T) -> u64 {
    let mut s = DefaultHasher::new();
    t.hash(&mut s);
    s.finish()
}

/// Builds the relative path from one module to another, e.g. `./address` or
/// `../shared/address`. Targets that need an extension append their own.
pub fn relative_module_path(from_module_path: &str, to_module_path: &str) -> String {
    let mut from_dir = module_path_parts(from_module_path);
    from_dir.pop();

    let to_parts = module_path_parts(to_module_path);
    let common_len = from_dir
        .iter()
        .zip(&to_parts)
        .take_while(|(left, right)| left == right)
        .count();

    let mut relative_parts = vec![".."; from_dir.len().saturating_sub(common_len)];
    relative_parts.extend(to_parts[common_len..].iter().copied());

    let path = relative_parts.join("/");
    if path.starts_with("..") {
        path
    } else {
        format!("./{path}")
    }
}

pub fn module_path_parts(module_path: &str) -> Vec<&str> {
    module_path
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documentation_strips_continuation_stars() {
        let source = "/**\n * First line.\n *   indented\n *\n * Last.\n */";
        let token = TokenData::new(0, source.len());
        assert_eq!(
            extract_documentation(&token, source),
            "First line.\n  indented\n\nLast."
        );
    }

    #[test]
    fn single_line_documentation_is_trimmed() {
        let source = "/** Only line. */";
        let token = TokenData::new(0, source.len());
        assert_eq!(extract_documentation(&token, source), "Only line.");
    }

    #[test]
    fn prepare_output_folder_clears_once_and_rejects_unsafe_targets() {
        let root = std::env::temp_dir().join(format!(
            "xenomorph-output-override-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let target = root.join("generated");
        fs::create_dir_all(target.join("nested")).unwrap();
        fs::write(target.join("stale.txt"), "stale").unwrap();
        fs::write(target.join("nested/old.txt"), "old").unwrap();

        // Disabled override leaves existing files untouched.
        prepare_output_folder(&root, Path::new("generated"), false).unwrap();
        assert!(target.join("stale.txt").exists());

        // Reject workspace root and ancestor directories.
        assert!(prepare_output_folder(&root, Path::new("."), true).is_err());
        assert!(prepare_output_folder(&root, Path::new(".."), true).is_err());

        // First override clears existing files and recreates the folder.
        prepare_output_folder(&root, Path::new("./generated"), true).unwrap();
        assert!(target.is_dir());
        assert!(!target.join("stale.txt").exists());
        assert!(!target.join("nested").exists());

        // Subsequent calls within the same run preserve newly written files.
        fs::write(target.join("fresh.txt"), "fresh").unwrap();
        prepare_output_folder(&root, Path::new("generated"), true).unwrap();
        assert!(target.join("fresh.txt").exists());

        // Resetting for a new generation session clears the folder again.
        reset_prepared_output_folders();
        prepare_output_folder(&root, Path::new("generated"), true).unwrap();
        assert!(target.is_dir());
        assert!(!target.join("fresh.txt").exists());

        fs::remove_dir_all(&root).unwrap();
    }
}
