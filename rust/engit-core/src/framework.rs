//! Envoy framework integration and stack publishing owned by Engit.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::Utc;
use envoy_core::stack::Stack;
use envoy_core::stack_registry::is_stack_name;

use crate::error::{EngitError, Result};

/// Preferred canonical stack publish root environment variable.
pub const STACK_PUBLISH_ROOT_VAR: &str = "ENVOY_STACK_PUBLISH_ROOT";

const TIMESTAMP_FORMAT: &str = "%Y-%m-%d-%H%M%S";

fn default_stack_root_from_env() -> Result<PathBuf> {
    if let Some(root) = env::var_os(STACK_PUBLISH_ROOT_VAR).filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(root));
    }

    Err(EngitError::Framework(format!(
        "No --output specified and {STACK_PUBLISH_ROOT_VAR} is not set."
    )))
}

fn current_timestamp() -> String {
    Utc::now().format(TIMESTAMP_FORMAT).to_string()
}

fn publish_stack_at(
    stack_root: &Path,
    source: &Path,
    dry_run: bool,
    timestamp: &str,
) -> Result<PathBuf> {
    publish_stack_at_with_compilation(stack_root, source, dry_run, timestamp, true)
}

fn publish_stack_at_with_compilation(
    stack_root: &Path,
    source: &Path,
    dry_run: bool,
    timestamp: &str,
    compile: bool,
) -> Result<PathBuf> {
    if !source.is_file() {
        return Err(EngitError::Validation(format!(
            "Source stack file does not exist: {}",
            source.display()
        )));
    }

    let stack = Stack::new(source).map_err(|error| EngitError::Framework(error.to_string()))?;
    let source_path = stack.path();
    let name = source_path
        .file_stem()
        .and_then(|value| value.to_str())
        .filter(|value| is_stack_name(value))
        .ok_or_else(|| {
            EngitError::Validation(format!(
                "Stack filename must contain a valid stack name: {}",
                source_path.display()
            ))
        })?;
    let parent_name = source_path
        .parent()
        .and_then(Path::file_name)
        .and_then(|value| value.to_str());
    if parent_name != Some(name) {
        return Err(EngitError::Validation(format!(
            "Stack source parent directory must match filename stem {name:?}: {}",
            source_path.display()
        )));
    }

    let name_dir = stack_root.join(name);
    let version_dir = name_dir.join(timestamp);
    let destination = version_dir.join(format!("{name}.estack"));

    if dry_run {
        if compile {
            envoy_core::compiled_stack::compile(source_path)
                .map_err(|error| EngitError::Framework(error.to_string()))?;
            println!(
                "Would compile: {}",
                destination.with_extension("estackc").display()
            );
        }
        println!("Would publish: {}", source_path.display());
        println!("          to: {}", destination.display());
        return Ok(destination);
    }

    fs::create_dir_all(&name_dir).map_err(|source| EngitError::io(&name_dir, source))?;
    fs::create_dir(&version_dir).map_err(|source| {
        if source.kind() == io::ErrorKind::AlreadyExists {
            EngitError::Publish(format!(
                "Stack version already exists and is immutable: {}",
                version_dir.display()
            ))
        } else {
            EngitError::io(&version_dir, source)
        }
    })?;

    let staged_destination = version_dir.join(format!(".{name}.{}.estack", std::process::id()));
    let result = (|| {
        fs::copy(source_path, &staged_destination)
            .map_err(|source| EngitError::io(&destination, source))?;
        if compile {
            let contents = envoy_core::compiled_stack::compile(&staged_destination)
                .map_err(|error| EngitError::Framework(error.to_string()))?;
            let compiled = destination.with_extension("estackc");
            let staged_compiled =
                version_dir.join(format!(".{name}.estackc.{}.tmp", std::process::id()));
            fs::write(&staged_compiled, contents)
                .map_err(|source| EngitError::io(&staged_compiled, source))?;
            fs::rename(&staged_compiled, &compiled)
                .map_err(|source| EngitError::io(&compiled, source))?;
        }
        fs::rename(&staged_destination, &destination)
            .map_err(|source| EngitError::io(&destination, source))?;
        Ok(())
    })();
    if let Err(error) = result {
        if let Err(cleanup) = fs::remove_dir_all(&version_dir) {
            return Err(EngitError::Publish(format!(
                "{error}; could not remove incomplete publication {}: {cleanup}",
                version_dir.display()
            )));
        }
        return Err(error);
    }

    Ok(destination)
}

/// Publish a stack using its filename as the registry name.
pub fn run_publish_stack(
    stack_root: Option<&Path>,
    source: &Path,
    dry_run: bool,
) -> Result<PathBuf> {
    let stack_root = match stack_root {
        Some(path) => path.to_path_buf(),
        None => default_stack_root_from_env()?,
    };

    publish_stack_at(&stack_root, source, dry_run, &current_timestamp())
}

/// Publish a stack, optionally omitting its compiled metadata.
pub fn run_publish_stack_with_compilation(
    stack_root: Option<&Path>,
    source: &Path,
    dry_run: bool,
    compile: bool,
) -> Result<PathBuf> {
    let stack_root = match stack_root {
        Some(path) => path.to_path_buf(),
        None => default_stack_root_from_env()?,
    };
    publish_stack_at_with_compilation(&stack_root, source, dry_run, &current_timestamp(), compile)
}

#[cfg(test)]
mod tests {
    use std::ffi::{OsStr, OsString};
    use std::fs;
    use std::path::{Path, PathBuf};

    use tempfile::tempdir;

    use super::{
        current_timestamp, default_stack_root_from_env, publish_stack_at,
        publish_stack_at_with_compilation, run_publish_stack, STACK_PUBLISH_ROOT_VAR,
    };
    use crate::ENVOY_ENV_MUTEX;
    use envoy_core::stack::Stack;
    use regex::Regex;

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: Option<&OsStr>) -> Self {
            let previous = std::env::var_os(key);
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
            Self { key, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn write_stack_source(root: &Path, name: &str) -> PathBuf {
        let bundle = root.join(format!("{name}-bundle"));
        fs::create_dir_all(bundle.join(".envoy")).expect("failed to create bundle");
        let source_dir = root.join(name);
        fs::create_dir_all(&source_dir).expect("failed to create stack source directory");
        let source = source_dir.join(format!("{name}.estack"));
        let contents = format!("bundles:\n  - path: '{}'\n", bundle.display());
        fs::write(&source, &contents).expect("failed to write source stack");
        // Main and the release-prepared dependency pin span the Stack name schema change.
        if Stack::new(&source).is_err() {
            let legacy_contents = format!("name: {name}\n{contents}");
            fs::write(&source, legacy_contents).expect("failed to write legacy source stack");
        }
        source
    }

    fn publish_test_bundle(bundle: &Path, output: &Path, version: &str, force: bool) -> PathBuf {
        crate::publish::bundle_publish(
            bundle,
            &crate::publish::BundlePublishOptions {
                output_dir: output,
                version,
                create_zip: false,
                extra_includes: &[],
                extra_excludes: &[],
                force,
                dry_run: false,
            },
        )
        .expect("publish Bundle")
        .directory
    }

    #[test]
    fn publishes_stack_to_immutable_version_directory() {
        let temp = tempdir().expect("failed to create temp dir");
        let source = write_stack_source(temp.path(), "studio");

        let stack_root = temp.path().join("stacks");
        let name_dir = stack_root.join("studio");
        let published = publish_stack_at(&stack_root, &source, false, "2026-08-01-152345")
            .unwrap_or_else(|error| panic!("stack should publish: {error}"));

        assert!(published.is_file());
        assert_eq!(
            published,
            name_dir.join("2026-08-01-152345").join("studio.estack")
        );
        assert_eq!(
            fs::read_to_string(&published).expect("published file should be readable"),
            fs::read_to_string(&source).expect("source file should be readable")
        );
    }

    #[test]
    fn publish_leaves_no_staging_artifacts_behind() {
        let temp = tempdir().expect("failed to create temp dir");
        let source = write_stack_source(temp.path(), "studio");
        let stack_root = temp.path().join("stacks");

        publish_stack_at(&stack_root, &source, false, "2026-08-01-152345")
            .unwrap_or_else(|error| panic!("stack should publish: {error}"));

        let version_dir = stack_root.join("studio").join("2026-08-01-152345");
        let mut entries: Vec<_> = fs::read_dir(&version_dir)
            .expect("version directory should be readable")
            .map(|entry| {
                entry
                    .expect("directory entry should be readable")
                    .file_name()
            })
            .collect();
        entries.sort();

        assert_eq!(
            entries,
            vec![
                OsStr::new("studio.estack").to_os_string(),
                OsStr::new("studio.estackc").to_os_string(),
            ],
            "version directory should contain the Stack and sidecar, no staging artifacts"
        );
    }

    #[test]
    fn existing_version_keeps_both_stack_and_sidecar() {
        let temp = tempdir().expect("temporary directory");
        let source = write_stack_source(temp.path(), "studio");
        let root = temp.path().join("stacks");
        let published =
            publish_stack_at(&root, &source, false, "2026-08-01-152345").expect("first publish");
        let sidecar = published.with_extension("estackc");
        let original_stack = fs::read(&published).expect("published Stack");
        let original_sidecar = fs::read(&sidecar).expect("published sidecar");
        fs::write(
            &source,
            format!("{}\n# changed\n", fs::read_to_string(&source).unwrap()),
        )
        .expect("change source");

        let error = publish_stack_at(&root, &source, false, "2026-08-01-152345")
            .expect_err("cannot republish a version");
        assert!(error.to_string().contains("immutable"));
        assert_eq!(fs::read(&published).unwrap(), original_stack);
        assert_eq!(fs::read(&sidecar).unwrap(), original_sidecar);
    }

    #[test]
    fn interrupted_publisher_does_not_expose_a_partial_stack() {
        const CHILD_ROOT: &str = "ENGIT_TEST_INTERRUPTED_STACK_ROOT";
        const TEST_NAME: &str =
            "framework::tests::interrupted_publisher_does_not_expose_a_partial_stack";
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            let root = PathBuf::from(root);
            publish_stack_at(
                &root.join("stacks"),
                &root.join("studio").join("studio.estack"),
                false,
                "new",
            )
            .expect("child publication");
            panic!("publisher finished before it could be interrupted");
        }

        let temp = tempdir().expect("temporary directory");
        let source = write_stack_source(temp.path(), "studio");
        let bundle = temp.path().join("studio-bundle");
        fs::write(
            bundle.join(".bundle"),
            r#"{"bndlid":"gt:studio","version":"1.0.0"}"#,
        )
        .expect("published Bundle marker");
        fs::write(
            bundle.join(".envoy").join("global_env.json"),
            format!(r#"{{"VALUE":"{}"}}"#, "x".repeat(8 * 1024 * 1024)),
        )
        .expect("large environment keeps compilation in progress");
        let stack_root = temp.path().join("stacks");
        let old = stack_root.join("studio").join("old");
        fs::create_dir_all(&old).expect("old publication directory");
        fs::copy(&source, old.join("studio.estack")).expect("old publication");

        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ROOT, temp.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start publisher");
        let staged = stack_root
            .join("studio")
            .join("new")
            .join(format!(".studio.{}.estack", child.id()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut found = false;
        while std::time::Instant::now() < deadline {
            if staged.is_file() {
                found = true;
                break;
            }
            if child.try_wait().expect("publisher status").is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        if child.try_wait().expect("publisher status").is_none() {
            child.kill().expect("interrupt publisher");
        }
        child.wait().expect("reap publisher");
        assert!(found, "publisher never reached the staging phase");
        assert!(
            !stack_root
                .join("studio")
                .join("new")
                .join("studio.estack")
                .exists(),
            "an interrupted publication must not expose the final Stack"
        );

        let _lock = crate::ENVOY_ENV_MUTEX
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let _roots = EnvVarGuard::set("ENVOY_STACK_ROOTS", Some(stack_root.as_os_str()));
        let versions = envoy_core::stack_registry::list_stack_versions("studio");
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].0, "old");
    }

    #[test]
    fn publish_can_omit_compilation() {
        let temp = tempdir().expect("failed to create temp dir");
        let source = write_stack_source(temp.path(), "studio");
        fs::write(temp.path().join("studio-bundle").join(".bundle"), "{}")
            .expect("invalid marker is ignored when compilation is disabled");
        let published = publish_stack_at_with_compilation(
            &temp.path().join("stacks"),
            &source,
            false,
            "2026-08-01-152345",
            false,
        )
        .expect("publishes without compilation");
        assert!(published.is_file());
        assert!(!published.with_extension("estackc").exists());
    }

    #[test]
    fn published_sidecar_matches_the_final_stack_and_bundle() {
        let temp = tempdir().expect("failed to create temp dir");
        let source = write_stack_source(temp.path(), "studio");
        let bundle = temp.path().join("studio-bundle");
        fs::write(
            bundle.join(".bundle"),
            r#"{"bndlid":"gt:studio","version":"1.0.0"}"#,
        )
        .expect("bundle marker");
        fs::write(
            bundle.join(".envoy").join("global_env.json"),
            r#"{"PROJECT":"studio"}"#,
        )
        .expect("global environment");
        let published = publish_stack_at(
            &temp.path().join("stacks"),
            &source,
            false,
            "2026-08-01-152345",
        )
        .expect("publish");
        let sidecar = fs::read(published.with_extension("estackc")).expect("sidecar");
        let stack_bytes = fs::read(&published).expect("published Stack");
        let bundle_infos = Stack::new(&published)
            .expect("published Stack loads")
            .bundle_infos()
            .expect("Bundle info");
        envoy_core::compiled_stack::decode(&sidecar, &stack_bytes)
            .expect("sidecar matches source")
            .validate(&bundle_infos)
            .expect("sidecar matches final Bundles");
    }

    #[test]
    fn stack_compiles_an_existing_multihyphen_bundle_publish() {
        let temp = tempdir().unwrap();
        let bundle = temp.path().join("gt-ext-python");
        fs::create_dir_all(bundle.join(".envoy")).unwrap();
        fs::write(
            bundle.join(".envoy").join("commands.json"),
            r#"{"run":{"environment":[]}}"#,
        )
        .unwrap();
        let published_bundle =
            publish_test_bundle(&bundle, &temp.path().join("bundles"), "1.0", false);
        let marker: serde_json::Value =
            serde_json::from_slice(&fs::read(published_bundle.join(".bundle")).unwrap()).unwrap();
        assert_eq!(marker["bndlid"], "gt:ext:python");

        let source = write_stack_source(temp.path(), "studio");
        fs::write(
            &source,
            format!("bundles:\n  - path: '{}'\n", published_bundle.display()),
        )
        .unwrap();
        let published = publish_stack_at(&temp.path().join("stacks"), &source, false, "test")
            .expect("compile legacy Bundle");
        let stack = Stack::new(&published).unwrap();
        let infos = stack.bundle_infos().unwrap();
        assert_eq!(infos[0].bndlid(), "gt:ext:python");
        envoy_core::compiled_stack::decode(
            &fs::read(published.with_extension("estackc")).unwrap(),
            &fs::read(&published).unwrap(),
        )
        .unwrap()
        .validate(&infos)
        .expect("compiled identity is preserved");
    }

    #[test]
    fn dev_bundle_forced_republish_refreshes_the_cached_copy() {
        let temp = tempdir().unwrap();
        let bundle = temp.path().join("gt-devtool");
        fs::create_dir_all(bundle.join(".envoy")).unwrap();
        fs::write(
            bundle.join(".envoy").join("commands.json"),
            r#"{"run":{"environment":[]}}"#,
        )
        .unwrap();
        let global = bundle.join(".envoy").join("global_env.json");
        fs::write(&global, r#"{"VALUE":"old"}"#).unwrap();
        let bundle_root = temp.path().join("bundles");
        let published_bundle = publish_test_bundle(&bundle, &bundle_root, "dev", false);
        let source = write_stack_source(temp.path(), "studio");
        fs::write(
            &source,
            format!("bundles:\n  - path: '{}'\n", published_bundle.display()),
        )
        .unwrap();
        let stack_root = temp.path().join("stacks");
        let error = publish_stack_at(&stack_root, &source, false, "compiled").unwrap_err();
        assert!(error.to_string().contains("--no-compile"), "{error}");
        let stack = publish_stack_at_with_compilation(&stack_root, &source, false, "live", false)
            .expect("explicitly publish without compiled metadata");
        assert!(!stack.with_extension("estackc").exists());
        fs::write(global, r#"{"VALUE":"new"}"#).unwrap();
        publish_test_bundle(&bundle, &bundle_root, "dev", true);

        let infos = Stack::new(&stack).unwrap().bundle_infos().unwrap();
        let mut registry = envoy_core::commands::CommandRegistry::empty();
        registry.load_from_bundles(&infos);
        let settings = envoy_core::bundle_store::CacheSettings::resolve_with(
            |_| None,
            None,
            temp.path().join("cache"),
        );
        let (registry, bundles) = envoy_core::bundle_store::cache_for_command(
            registry,
            Some(infos),
            "run",
            None,
            &settings,
        )
        .expect("cache the command's Bundles");
        let bundles = bundles.unwrap();
        let (env, _) =
            envoy_core::runtime::prepare_env("run", &registry, Some(&bundles), false, None, None)
                .expect("live republished environment");
        assert_eq!(env.get("VALUE").map(String::as_str), Some("new"));
        // Development Bundles are cached like any other; the forced republish
        // must refresh the cached copy so the environment reflects the change.
        let cached_root = fs::canonicalize(&bundles[0].root).unwrap();
        let cache_root = temp.path().join("cache");
        assert!(
            cache_root.is_dir(),
            "cache root was not created at {cache_root:?}"
        );
        let cache_root = fs::canonicalize(cache_root).unwrap();
        assert!(
            cached_root.starts_with(&cache_root),
            "dev Bundle cached at {cached_root:?}, expected under {cache_root:?}"
        );
    }

    #[test]
    fn compilation_checks_bundle_paths_at_the_published_location() {
        let temp = tempdir().expect("failed to create temp dir");
        let source = write_stack_source(temp.path(), "studio");
        fs::write(&source, "bundles:\n  - path: '../studio-bundle'\n").expect("relative Stack");
        let root = temp.path().join("stacks");
        let error =
            publish_stack_at_with_compilation(&root, &source, false, "2026-08-01-152345", true)
                .expect_err("relative Bundle is missing from the published location");
        assert!(error.to_string().contains("Invalid bundle path"), "{error}");
        assert!(!root.join("studio").join("2026-08-01-152345").exists());
    }

    #[test]
    fn compilation_failure_does_not_publish_a_stack() {
        let temp = tempdir().expect("failed to create temp dir");
        let source = write_stack_source(temp.path(), "studio");
        let bundle = temp.path().join("studio-bundle");
        fs::write(bundle.join(".bundle"), "{}").expect("invalid published marker");
        let root = temp.path().join("stacks");
        let error =
            publish_stack_at_with_compilation(&root, &source, false, "2026-08-01-152345", true)
                .expect_err("compilation must fail");
        assert!(error.to_string().contains("compiled Stack"));
        assert!(!root.join("studio").join("2026-08-01-152345").exists());
    }

    #[test]
    fn current_timestamp_uses_year_month_day_dash_time_format() {
        let timestamp = current_timestamp();
        let pattern = Regex::new(r"^\d{4}-\d{2}-\d{2}-\d{6}$").expect("regex should compile");

        assert!(
            pattern.is_match(&timestamp),
            "unexpected timestamp format: {timestamp}"
        );
    }

    #[test]
    fn publish_requires_source_parent_to_match_filename() {
        let temp = tempdir().expect("failed to create temp dir");
        let valid_source = write_stack_source(temp.path(), "studio");
        let wrong_dir = temp.path().join("custom");
        fs::create_dir_all(&wrong_dir).expect("failed to create mismatched directory");
        let source = wrong_dir.join("studio.estack");
        fs::copy(valid_source, &source).expect("failed to copy stack fixture");

        let error = run_publish_stack(Some(&temp.path().join("stacks")), &source, false)
            .expect_err("mismatched source layout should fail");

        assert!(error.to_string().contains("parent directory must match"));
    }

    #[test]
    fn dry_run_validates_without_writing() {
        let temp = tempdir().expect("failed to create temp dir");
        let source = write_stack_source(temp.path(), "studio");
        let stack_root = temp.path().join("stacks");

        let destination = publish_stack_at(&stack_root, &source, true, "2026-08-01-152345")
            .expect("dry run should succeed");

        assert_eq!(
            destination,
            stack_root
                .join("studio")
                .join("2026-08-01-152345")
                .join("studio.estack")
        );
        assert!(!stack_root.exists());
    }

    #[test]
    fn stack_publish_root_resolves_from_canonical_environment_variable() {
        let _lock = ENVOY_ENV_MUTEX.lock().expect("env mutex poisoned");
        let temp = tempdir().expect("failed to create temp dir");
        let preferred = temp.path().join("preferred");
        let _preferred_guard =
            EnvVarGuard::set(STACK_PUBLISH_ROOT_VAR, Some(preferred.as_os_str()));
        let _legacy_guard = EnvVarGuard::set("ENVOY_STACK_ROOTS", None);

        assert_eq!(
            default_stack_root_from_env().expect("publish root should resolve"),
            preferred
        );
    }

    #[test]
    fn stack_publish_root_ignores_legacy_runtime_roots_variable() {
        let _lock = ENVOY_ENV_MUTEX.lock().expect("env mutex poisoned");
        let temp = tempdir().expect("failed to create temp dir");
        let legacy_roots =
            std::env::join_paths([temp.path().join("legacy")]).expect("failed to join stack roots");
        let _preferred_guard = EnvVarGuard::set(STACK_PUBLISH_ROOT_VAR, None);
        let _legacy_guard = EnvVarGuard::set("ENVOY_STACK_ROOTS", Some(legacy_roots.as_os_str()));

        let error = default_stack_root_from_env()
            .expect_err("legacy ENVOY_STACK_ROOTS must not be used for publishing");

        assert!(error.to_string().contains(STACK_PUBLISH_ROOT_VAR));
    }
}
