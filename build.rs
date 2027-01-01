use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.lock");
    println!("cargo:rerun-if-changed=src/examples");
    println!("cargo:rerun-if-env-changed=ULAM_EXAMPLES_DIR");

    let manifest_directory =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set"));
    let out_directory = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR must be set"));
    let mut examples: BTreeMap<String, PathBuf> = BTreeMap::new();

    // Always include tracked fallback examples first.
    collect_ulam_files(&manifest_directory.join("src/examples"), &mut examples);

    // Override/extend with the full ulam examples directory when available.
    if let Some(ulam_examples_directory) = find_ulam_examples_directory(&manifest_directory) {
        println!(
            "cargo:rerun-if-changed={}",
            ulam_examples_directory.display()
        );
        collect_ulam_files(&ulam_examples_directory, &mut examples);
    } else {
        println!(
            "cargo:warning=Could not locate full ulam examples directory; using tracked src/examples fallback"
        );
    }

    // Sort oldest-first (tie-break by name) so adding new examples appends at the
    // end and preserves the shared LLM KV-cache prefix.
    let mut sorted_examples: Vec<(std::time::SystemTime, String, PathBuf)> = examples
        .into_iter()
        .map(|(file_name, file_path)| {
            let modified_time = fs::metadata(&file_path)
                .and_then(|metadata| metadata.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            (modified_time, file_name, file_path)
        })
        .collect();
    sorted_examples.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));

    let mut generated = String::from("pub const BUNDLED_EXAMPLES: &[(&str, &str)] = &[\n");
    for (_modified_time, file_name, file_path) in &sorted_examples {
        let escaped_name = escape_rust_string(file_name);
        let escaped_path = escape_rust_string(&file_path.to_string_lossy());
        generated.push_str(&format!(
            "    (\"{escaped_name}\", include_str!(\"{escaped_path}\")),\n"
        ));
    }
    generated.push_str("];\n");

    let output_path = out_directory.join("bundled_examples.rs");
    fs::write(&output_path, generated).expect("failed to write generated bundled_examples.rs");

    let cache_version = compute_cache_version(&manifest_directory);
    println!("cargo:rustc-env=ULLAMA_CACHE_VERSION={cache_version}");
}

fn compute_cache_version(manifest_directory: &Path) -> String {
    let package_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    let lock_path = manifest_directory.join("Cargo.lock");
    let ulam_entry = fs::read_to_string(&lock_path)
        .ok()
        .and_then(|contents| {
            let mut in_ulam = false;
            let mut version = String::new();
            let mut source = String::new();
            for line in contents.lines() {
                let trimmed = line.trim();
                if trimmed == "[[package]]" {
                    if in_ulam {
                        break;
                    }
                    continue;
                }
                if trimmed == r#"name = "ulam""# {
                    in_ulam = true;
                    continue;
                }
                if in_ulam {
                    if let Some(rest) = trimmed.strip_prefix("version = ") {
                        version = rest.trim_matches('"').to_string();
                    } else if let Some(rest) = trimmed.strip_prefix("source = ") {
                        source = rest.trim_matches('"').to_string();
                    }
                }
            }
            if in_ulam {
                Some(format!("{version}|{source}"))
            } else {
                None
            }
        })
        .unwrap_or_else(|| "unknown".to_string());
    format!("{package_version}|{ulam_entry}")
}

fn find_ulam_examples_directory(manifest_directory: &Path) -> Option<PathBuf> {
    if let Ok(explicit_directory) = env::var("ULAM_EXAMPLES_DIR") {
        let candidate = PathBuf::from(explicit_directory);
        if has_ulam_files(&candidate) {
            return Some(candidate);
        }
    }

    let sibling_checkout = manifest_directory.join("../iso-hex-renderer/ulam/examples");
    if has_ulam_files(&sibling_checkout) {
        return Some(sibling_checkout);
    }

    let cargo_home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")))?;
    let git_checkouts_directory = cargo_home.join("git/checkouts");
    let checkout_entries = fs::read_dir(git_checkouts_directory).ok()?;

    let mut best_candidate: Option<(std::time::SystemTime, PathBuf)> = None;
    for checkout_entry in checkout_entries.flatten() {
        let checkout_name = checkout_entry.file_name().to_string_lossy().into_owned();
        if !checkout_name.starts_with("ulam-") {
            continue;
        }
        let Ok(revision_entries) = fs::read_dir(checkout_entry.path()) else {
            continue;
        };
        for revision_entry in revision_entries.flatten() {
            let candidate = revision_entry.path().join("examples");
            if !has_ulam_files(&candidate) {
                continue;
            }
            let modified_time = fs::metadata(&candidate)
                .and_then(|metadata| metadata.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            match &best_candidate {
                Some((best_time, _)) if modified_time <= *best_time => {}
                _ => best_candidate = Some((modified_time, candidate)),
            }
        }
    }

    best_candidate.map(|(_time, path)| path)
}

fn has_ulam_files(directory: &Path) -> bool {
    let Ok(entries) = fs::read_dir(directory) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        path.is_file() && path.extension().is_some_and(|extension| extension == "ulam")
    })
}

fn collect_ulam_files(directory: &Path, examples: &mut BTreeMap<String, PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().is_some_and(|extension| extension == "ulam")
            && let Some(file_name) = path.file_name()
        {
            let file_name_string = file_name.to_string_lossy().into_owned();
            let canonical_path = fs::canonicalize(&path).unwrap_or(path);
            examples.insert(file_name_string, canonical_path);
        }
    }
}

fn escape_rust_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}
