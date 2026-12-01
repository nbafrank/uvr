//! User and system configuration (`uvr.toml`, #322).
//!
//! Configuration files live in the user config directory
//! (`$XDG_CONFIG_HOME/uvr/uvr.toml` or `~/.config/uvr/uvr.toml` on Unix/macOS;
//! `%APPDATA%\uvr\uvr.toml` on Windows) and the system config directory
//! (`/etc/uvr/uvr.toml` on Unix/macOS; `%ProgramData%\uvr\uvr.toml` on
//! Windows).
//!
//! Precedence (highest to lowest):
//! 1. Environment variables (`UVR_DEFAULT_INDEX`)
//! 2. Project `uvr.toml` (`[[sources]]`)
//! 3. User config (`UVR_CONFIG_FILE` or `~/.config/uvr/uvr.toml`)
//! 4. System config (`/etc/uvr/uvr.toml`)
//! 5. Built-in defaults (`https://cran.r-project.org`)
//!
//! `UVR_NO_CONFIG=1` skips loading both user and system config files while
//! still honouring explicit environment variables such as `UVR_DEFAULT_INDEX`.
//!
//! Global configuration is intentionally excluded from `uvr.toml`'s lock
//! fingerprint: `uvr.lock` records each resolved package's concrete source URL
//! so collaborators without the global config can still `uvr sync --frozen`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::env_vars;
use crate::error::{Result, UvrError};
use crate::manifest::PackageSource;

/// Filename for user and system configuration files.
pub const GLOBAL_CONFIG_FILE: &str = "uvr.toml";

/// Synthetic repository name used when `default-index` / `UVR_DEFAULT_INDEX`
/// replaces the built-in CRAN index.
pub const DEFAULT_INDEX_SOURCE_NAME: &str = "default";

/// Global configuration loaded from user and system `uvr.toml` files and
/// environment variables (#322).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GlobalConfig {
    /// Replacement for the default CRAN index (`https://cran.r-project.org`),
    /// e.g. an internal Posit Package Manager repository.
    #[serde(
        default,
        rename = "default-index",
        alias = "default_index",
        skip_serializing_if = "Option::is_none"
    )]
    pub default_index: Option<String>,

    /// Global CRAN-like repositories checked after project `[[sources]]` and
    /// before Bioconductor and the default index.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<PackageSource>,
}

/// Merged global configuration together with the config files that were read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoadedGlobalConfig {
    pub config: GlobalConfig,
    pub loaded_files: Vec<PathBuf>,
}

impl GlobalConfig {
    /// Load and merge system config, user config (or `UVR_CONFIG_FILE`), and
    /// `UVR_DEFAULT_INDEX`.
    pub fn load() -> Result<LoadedGlobalConfig> {
        let no_config = env_vars::no_config();
        let env_default_index = env_vars::default_index();
        let system_path = env_vars::system_config_dir().join(GLOBAL_CONFIG_FILE);
        let (user_path, explicit_user_file) = match env_vars::config_file() {
            Some(path) => (Some(path), true),
            None => (
                env_vars::user_config_dir().map(|d| d.join(GLOBAL_CONFIG_FILE)),
                false,
            ),
        };
        Self::load_from_paths(
            Some(&system_path),
            user_path.as_deref(),
            explicit_user_file,
            env_default_index,
            no_config,
        )
    }

    /// Pure, path-injectable loader for unit tests.
    pub fn load_from_paths(
        system_path: Option<&Path>,
        user_path: Option<&Path>,
        explicit_user_file: bool,
        env_default_index: Option<String>,
        no_config: bool,
    ) -> Result<LoadedGlobalConfig> {
        let mut loaded_files = Vec::new();
        let mut merged_default_index: Option<String> = None;
        let mut merged_sources: Vec<PackageSource> = Vec::new();
        let mut seen_names: HashSet<String> = HashSet::new();

        if !no_config {
            let user_cfg = if let Some(path) = user_path {
                if explicit_user_file || path.exists() {
                    let cfg = load_file(path)?;
                    loaded_files.push(path.to_path_buf());
                    Some(cfg)
                } else {
                    None
                }
            } else {
                None
            };

            let system_cfg = match system_path {
                Some(path) if path.exists() => {
                    // Avoid reading the same file twice if UVR_CONFIG_FILE points at /etc/uvr/uvr.toml.
                    let same_as_user = user_path
                        .filter(|_| !loaded_files.is_empty())
                        .is_some_and(|u| same_file(u, path));
                    if same_as_user {
                        None
                    } else {
                        let cfg = load_file(path)?;
                        loaded_files.push(path.to_path_buf());
                        Some(cfg)
                    }
                }
                _ => None,
            };

            // User config takes priority over system config.
            for cfg in [user_cfg, system_cfg].into_iter().flatten() {
                if merged_default_index.is_none() {
                    merged_default_index = cfg.default_index;
                }
                for source in cfg.sources {
                    if seen_names.insert(source.name.clone()) {
                        merged_sources.push(source);
                    }
                }
            }
        }

        if let Some(raw_env) = env_default_index {
            let trimmed = raw_env.trim().to_string();
            validate_url(&trimmed, "UVR_DEFAULT_INDEX")?;
            merged_default_index = Some(trimmed);
        }

        Ok(LoadedGlobalConfig {
            config: GlobalConfig {
                default_index: merged_default_index,
                sources: merged_sources,
            },
            loaded_files,
        })
    }

    /// Merge project `[[sources]]` ahead of global `[[sources]]`.
    /// Project declarations win when both layers use the same source `name`.
    pub fn merge_sources(&self, project_sources: &[PackageSource]) -> Vec<PackageSource> {
        let mut out = Vec::with_capacity(project_sources.len() + self.sources.len());
        let mut seen: HashSet<&str> = HashSet::new();
        for source in project_sources.iter().chain(self.sources.iter()) {
            if seen.insert(source.name.as_str()) {
                out.push(source.clone());
            }
        }
        out
    }

    /// Represent `default_index` as a [`PackageSource`] so sync-time binary
    /// probing and repository authentication handle it uniformly.
    pub fn default_index_source(&self) -> Option<PackageSource> {
        self.default_index.as_ref().map(|url| PackageSource {
            name: DEFAULT_INDEX_SOURCE_NAME.to_string(),
            url: url.clone(),
        })
    }
}

fn load_file(path: &Path) -> Result<GlobalConfig> {
    let raw = std::fs::read_to_string(path).map_err(|e| {
        UvrError::Other(format!(
            "Failed to read config file {}: {e}",
            path.display()
        ))
    })?;
    let mut cfg: GlobalConfig = toml::from_str(&raw)
        .map_err(|e| UvrError::Other(format!("Invalid config file {}: {e}", path.display())))?;
    let origin = path.display().to_string();
    if let Some(ref mut url) = cfg.default_index {
        let trimmed = url.trim().to_string();
        validate_url(&trimmed, &format!("`default-index` in {origin}"))?;
        *url = trimmed;
    }
    let mut seen = HashSet::new();
    for source in &mut cfg.sources {
        source.name = source.name.trim().to_string();
        source.url = source.url.trim().to_string();
        if source.name.is_empty() {
            return Err(UvrError::Other(format!(
                "Invalid config file {origin}: [[sources]] entry has an empty name"
            )));
        }
        if !seen.insert(source.name.clone()) {
            return Err(UvrError::Other(format!(
                "Invalid config file {origin}: duplicate [[sources]] name '{}'",
                source.name
            )));
        }
        validate_url(
            &source.url,
            &format!("[[sources]] '{}' url in {origin}", source.name),
        )?;
    }
    Ok(cfg)
}

fn validate_url(url: &str, context: &str) -> Result<()> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(UvrError::Other(format!(
            "{context} must start with https:// or http:// (got {url:?})"
        )));
    }
    Ok(())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn missing_files_yield_empty_default() {
        let tmp = TempDir::new().unwrap();
        let loaded = GlobalConfig::load_from_paths(
            Some(&tmp.path().join("etc/uvr.toml")),
            Some(&tmp.path().join("user/uvr.toml")),
            false,
            None,
            false,
        )
        .unwrap();
        assert_eq!(loaded.config, GlobalConfig::default());
        assert!(loaded.loaded_files.is_empty());
    }

    #[test]
    fn user_config_overrides_system_and_env_overrides_both() {
        let tmp = TempDir::new().unwrap();
        let sys_path = tmp.path().join("etc.toml");
        let user_path = tmp.path().join("user.toml");
        std::fs::write(
            &sys_path,
            r#"
default-index = "https://sys.example/cran/latest"

[[sources]]
name = "shared"
url = "https://sys.example/shared"

[[sources]]
name = "corp"
url = "https://sys.example/corp"
"#,
        )
        .unwrap();
        std::fs::write(
            &user_path,
            r#"
default_index = "https://user.example/cran/latest"

[[sources]]
name = "shared"
url = "https://user.example/shared"

[[sources]]
name = "personal"
url = "https://user.example/personal"
"#,
        )
        .unwrap();

        let loaded =
            GlobalConfig::load_from_paths(Some(&sys_path), Some(&user_path), false, None, false)
                .unwrap();
        assert_eq!(
            loaded.loaded_files,
            vec![user_path.clone(), sys_path.clone()]
        );
        assert_eq!(
            loaded.config.default_index.as_deref(),
            Some("https://user.example/cran/latest")
        );
        let names: Vec<(&str, &str)> = loaded
            .config
            .sources
            .iter()
            .map(|s| (s.name.as_str(), s.url.as_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("shared", "https://user.example/shared"),
                ("personal", "https://user.example/personal"),
                ("corp", "https://sys.example/corp"),
            ]
        );

        // UVR_DEFAULT_INDEX wins over both files.
        let env_override = GlobalConfig::load_from_paths(
            Some(&sys_path),
            Some(&user_path),
            false,
            Some("https://env.example/cran/latest".into()),
            false,
        )
        .unwrap();
        assert_eq!(
            env_override.config.default_index.as_deref(),
            Some("https://env.example/cran/latest")
        );
    }

    #[test]
    fn no_config_skips_files_but_keeps_env_default_index() {
        let tmp = TempDir::new().unwrap();
        let user_path = tmp.path().join("user.toml");
        std::fs::write(
            &user_path,
            "default-index = \"https://user.example/cran\"\n[[sources]]\nname = \"x\"\nurl = \"https://x.example\"\n",
        )
        .unwrap();

        let loaded = GlobalConfig::load_from_paths(
            None,
            Some(&user_path),
            false,
            Some("https://env.example/cran".into()),
            true,
        )
        .unwrap();
        assert!(loaded.loaded_files.is_empty());
        assert!(loaded.config.sources.is_empty());
        assert_eq!(
            loaded.config.default_index.as_deref(),
            Some("https://env.example/cran")
        );
    }

    #[test]
    fn explicit_missing_config_file_is_an_error() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("does-not-exist.toml");
        let err =
            GlobalConfig::load_from_paths(None, Some(&missing), true, None, false).unwrap_err();
        assert!(
            err.to_string().contains("does-not-exist.toml"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn unknown_keys_and_bad_urls_are_rejected() {
        let tmp = TempDir::new().unwrap();
        let bad_key = tmp.path().join("bad-key.toml");
        std::fs::write(&bad_key, "r-version = \"4.5\"\n").unwrap();
        assert!(GlobalConfig::load_from_paths(None, Some(&bad_key), false, None, false).is_err());

        let bad_url = tmp.path().join("bad-url.toml");
        std::fs::write(&bad_url, "default-index = \"ftp://example.com/cran\"\n").unwrap();
        assert!(GlobalConfig::load_from_paths(None, Some(&bad_url), false, None, false).is_err());

        let dup = tmp.path().join("dup.toml");
        std::fs::write(
            &dup,
            "[[sources]]\nname = \"a\"\nurl = \"https://a.example\"\n[[sources]]\nname = \"a\"\nurl = \"https://b.example\"\n",
        )
        .unwrap();
        assert!(GlobalConfig::load_from_paths(None, Some(&dup), false, None, false).is_err());

        assert!(
            GlobalConfig::load_from_paths(None, None, false, Some("not-a-url".into()), false)
                .is_err()
        );
    }

    #[test]
    fn merge_sources_puts_project_first_and_deduplicates_by_name() {
        let global = GlobalConfig {
            default_index: None,
            sources: vec![
                PackageSource {
                    name: "internal".into(),
                    url: "https://global.example/internal".into(),
                },
                PackageSource {
                    name: "corp".into(),
                    url: "https://global.example/corp".into(),
                },
            ],
        };
        let project = vec![
            PackageSource {
                name: "local".into(),
                url: "https://proj.example/local".into(),
            },
            PackageSource {
                name: "internal".into(),
                url: "https://proj.example/internal".into(),
            },
        ];
        let merged = global.merge_sources(&project);
        let pairs: Vec<(&str, &str)> = merged
            .iter()
            .map(|s| (s.name.as_str(), s.url.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("local", "https://proj.example/local"),
                ("internal", "https://proj.example/internal"),
                ("corp", "https://global.example/corp"),
            ]
        );
    }
}
