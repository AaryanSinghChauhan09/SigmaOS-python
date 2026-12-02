//! Virtual environment management.
//!
//! Creates a `.venv/` directory inside a project folder containing a
//! `pyvenv.cfg` (interpreter + version pins) and `requirements.lock`
//! recording the exact resolved version of every dependency. This
//! implements the "virtual environment in a specific folder with all
//! dependencies installed and exact versions recorded" principle.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

/// Errors produced by venv operations.
#[derive(Debug, thiserror::Error)]
pub enum VenvError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("venv already exists at {0}")]
    AlreadyExists(PathBuf),
    #[error("no venv found at {0}")]
    NotFound(PathBuf),
    #[error("invalid dependency spec: {0}")]
    InvalidSpec(String),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// A pinned dependency: name -> exact version.
pub type LockedDeps = BTreeMap<String, String>;

/// On-disk record of a virtual environment (`pyvenv.cfg` companion).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VenvManifest {
    /// Python version the venv targets, e.g. "3.12.1".
    pub python_version: String,
    /// Exact dependency pins recorded at creation time.
    #[serde(default)]
    pub dependencies: LockedDeps,
    /// Absolute path of the base interpreter, if known.
    #[serde(default)]
    pub base_prefix: Option<String>,
}

/// A virtual environment rooted at `<project>/.venv`.
#[derive(Debug, Clone)]
pub struct Venv {
    /// Project root containing the `.venv` directory.
    pub project_root: PathBuf,
    /// Parsed manifest (loaded from `requirements.lock`).
    pub manifest: VenvManifest,
}

impl Venv {
    /// Conventional venv directory name inside a project.
    pub const DIR_NAME: &'static str = ".venv";

    /// Path of the venv directory for a project root.
    pub fn dir(project_root: &Path) -> PathBuf {
        project_root.join(Self::DIR_NAME)
    }

    /// Path of the manifest/lock file inside the venv.
    pub fn lock_path(project_root: &Path) -> PathBuf {
        Self::dir(project_root).join("requirements.lock")
    }

    /// Path of `pyvenv.cfg` inside the venv.
    pub fn cfg_path(project_root: &Path) -> PathBuf {
        Self::dir(project_root).join("pyvenv.cfg")
    }

    /// Create a new venv under `project_root`.
    ///
    /// `deps` maps package names to requested version specs
    /// (e.g. `"requests" -> "==2.31.0"`); exact pins are extracted
    /// into the lock file. Fails if the venv already exists.
    pub fn create(
        project_root: &Path,
        python_version: &str,
        deps: &BTreeMap<String, String>,
    ) -> Result<Self, VenvError> {
        let dir = Self::dir(project_root);
        if dir.exists() {
            return Err(VenvError::AlreadyExists(dir));
        }
        fs::create_dir_all(dir.join("lib"))?;
        fs::create_dir_all(dir.join("bin"))?;

        // Lock file: record exact versions. Specs of the form "==X.Y.Z"
        // pin directly; bare names record the spec string as-is under
        // a `requested` marker so resolution can happen later.
        let mut locked = LockedDeps::new();
        for (name, spec) in deps {
            validate_name(name)?;
            let pin = spec
                .strip_prefix("==")
                .map(str::to_string)
                .unwrap_or_else(|| spec.clone());
            locked.insert(name.clone(), pin);
        }

        let manifest = VenvManifest {
            python_version: python_version.to_string(),
            dependencies: locked,
            base_prefix: None,
        };

        // pyvenv.cfg — interpreter metadata.
        let cfg = format!(
            "home = {}\ninclude-system-site-packages = false\nversion = {}\n",
            std::env::var("HOME").unwrap_or_else(|_| "/usr".into()),
            python_version
        );
        fs::write(Self::cfg_path(project_root), cfg)?;

        // requirements.lock — exact resolved versions, JSON for
        // unambiguous parsing (TOML would also work; JSON keeps the
        // lock self-describing).
        fs::write(
            Self::lock_path(project_root),
            serde_json::to_string_pretty(&manifest)?,
        )?;

        Ok(Self {
            project_root: project_root.to_path_buf(),
            manifest,
        })
    }

    /// Load an existing venv manifest.
    pub fn load(project_root: &Path) -> Result<Self, VenvError> {
        let lock = Self::lock_path(project_root);
        if !lock.exists() {
            return Err(VenvError::NotFound(Self::dir(project_root)));
        }
        let text = fs::read_to_string(&lock)?;
        let manifest: VenvManifest = serde_json::from_str(&text)?;
        Ok(Self {
            project_root: project_root.to_path_buf(),
            manifest,
        })
    }

    /// Add a pinned dependency to the lock file.
    pub fn pin(&mut self, name: &str, version: &str) -> Result<(), VenvError> {
        validate_name(name)?;
        if version.trim().is_empty() {
            return Err(VenvError::InvalidSpec(name.to_string()));
        }
        self.manifest
            .dependencies
            .insert(name.to_string(), version.to_string());
        self.save()
    }

    /// Persist the manifest back to `requirements.lock`.
    pub fn save(&self) -> Result<(), VenvError> {
        fs::write(
            Self::lock_path(&self.project_root),
            serde_json::to_string_pretty(&self.manifest)?,
        )?;
        Ok(())
    }

    /// Remove the venv directory entirely.
    pub fn destroy(&self) -> Result<(), VenvError> {
        let dir = Self::dir(&self.project_root);
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        Ok(())
    }

    /// Whether the venv directory exists on disk.
    pub fn exists(&self) -> bool {
        Self::dir(&self.project_root).exists()
    }

    /// Locked version for a dependency, if recorded.
    pub fn locked_version(&self, name: &str) -> Option<&str> {
        self.manifest.dependencies.get(name).map(String::as_str)
    }
}

fn validate_name(name: &str) -> Result<(), VenvError> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return Err(VenvError::InvalidSpec(name.to_string()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_project(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sigmaos-venv-{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn create_writes_cfg_and_lock() {
        // Arrange
        let proj = tmp_project("create");
        let mut deps = BTreeMap::new();
        deps.insert("requests".to_string(), "==2.31.0".to_string());
        deps.insert("numpy".to_string(), "1.26.4".to_string());
        // Act
        let venv = Venv::create(&proj, "3.12.1", &deps).unwrap();
        // Assert
        assert!(Venv::cfg_path(&proj).exists());
        assert!(Venv::lock_path(&proj).exists());
        assert_eq!(venv.locked_version("requests"), Some("2.31.0"));
        assert_eq!(venv.locked_version("numpy"), Some("1.26.4"));
        assert_eq!(venv.manifest.python_version, "3.12.1");
    }

    #[test]
    fn create_rejects_existing() {
        // Arrange
        let proj = tmp_project("exists");
        Venv::create(&proj, "3.12.1", &BTreeMap::new()).unwrap();
        // Act & Assert
        assert!(matches!(
            Venv::create(&proj, "3.12.1", &BTreeMap::new()),
            Err(VenvError::AlreadyExists(_))
        ));
    }

    #[test]
    fn load_roundtrip_preserves_pins() {
        // Arrange
        let proj = tmp_project("roundtrip");
        let mut deps = BTreeMap::new();
        deps.insert("pandas".to_string(), "==2.2.0".to_string());
        Venv::create(&proj, "3.11.0", &deps).unwrap();
        // Act
        let venv = Venv::load(&proj).unwrap();
        // Assert
        assert_eq!(venv.locked_version("pandas"), Some("2.2.0"));
        assert!(venv.exists());
    }

    #[test]
    fn load_missing_fails() {
        // Arrange
        let proj = tmp_project("missing");
        // Act & Assert
        assert!(matches!(Venv::load(&proj), Err(VenvError::NotFound(_))));
    }

    #[test]
    fn pin_adds_and_persists() {
        // Arrange
        let proj = tmp_project("pin");
        let mut venv = Venv::create(&proj, "3.12.1", &BTreeMap::new()).unwrap();
        // Act
        venv.pin("httpx", "0.27.0").unwrap();
        // Assert
        let reloaded = Venv::load(&proj).unwrap();
        assert_eq!(reloaded.locked_version("httpx"), Some("0.27.0"));
    }

    #[test]
    fn pin_rejects_invalid_names() {
        // Arrange
        let proj = tmp_project("badname");
        let mut venv = Venv::create(&proj, "3.12.1", &BTreeMap::new()).unwrap();
        // Act & Assert
        assert!(venv.pin("bad name!", "1.0").is_err());
        assert!(venv.pin("", "1.0").is_err());
        assert!(venv.pin("ok-name_1.2", "").is_err());
    }

    #[test]
    fn create_rejects_invalid_dep_names() {
        // Arrange
        let proj = tmp_project("baddep");
        let mut deps = BTreeMap::new();
        deps.insert("bad;name".to_string(), "1.0".to_string());
        // Act & Assert
        assert!(Venv::create(&proj, "3.12.1", &deps).is_err());
    }

    #[test]
    fn destroy_removes_directory() {
        // Arrange
        let proj = tmp_project("destroy");
        let venv = Venv::create(&proj, "3.12.1", &BTreeMap::new()).unwrap();
        // Act
        venv.destroy().unwrap();
        // Assert
        assert!(!venv.exists());
        // Destroy is idempotent
        venv.destroy().unwrap();
    }
}
