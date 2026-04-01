use std::{env, fs, path::PathBuf};

use zed_extension_api::{self as zed, serde_json::Value, settings::LspSettings, Result};

struct Lean4Extension;

impl Lean4Extension {
    fn prefers_lake(worktree: &zed::Worktree) -> bool {
        let root = PathBuf::from(worktree.root_path());
        root.join("lakefile.lean").is_file() || root.join("lakefile.toml").is_file()
    }

    fn configured_command(lsp_settings: &LspSettings) -> Option<zed::Command> {
        let binary = lsp_settings.binary.as_ref()?;
        let path = binary.path.clone()?;
        let args = binary.arguments.clone().unwrap_or_default();
        let env = binary
            .env
            .clone()
            .map(|vars| vars.into_iter().collect())
            .unwrap_or_default();

        Some(zed::Command {
            command: path,
            args,
            env,
        })
    }

    fn find_tool(
        worktree: &zed::Worktree,
        shell_env: &[(String, String)],
        tool: &str,
    ) -> Option<String> {
        if let Some(path) = worktree.which(tool) {
            return Some(path);
        }

        let elan_home = shell_env
            .iter()
            .find_map(|(key, value)| (key == "ELAN_HOME").then_some(PathBuf::from(value)))
            .or_else(|| {
                shell_env.iter().find_map(|(key, value)| {
                    (key == "HOME" || key == "USERPROFILE")
                        .then_some(PathBuf::from(value).join(".elan"))
                })
            })?;

        let executable = match zed::current_platform().0 {
            zed::Os::Windows => format!("{tool}.exe"),
            zed::Os::Mac | zed::Os::Linux => tool.to_string(),
        };
        let candidate = elan_home.join("bin").join(executable);

        candidate.is_file().then(|| candidate.to_string_lossy().to_string())
    }

    fn install_elan(
        language_server_id: &zed::LanguageServerId,
        default_toolchain: &str,
    ) -> Result<()> {
        let (platform, arch) = zed::current_platform();
        let release = zed::latest_github_release(
            "leanprover/elan",
            zed::GithubReleaseOptions {
                require_assets: true,
                pre_release: false,
            },
        )?;

        let asset_name = format!(
            "elan-{}-{}.{}",
            match arch {
                zed::Architecture::Aarch64 => "aarch64",
                zed::Architecture::X8664 => "x86_64",
                zed::Architecture::X86 => {
                    return Err("32-bit x86 architecture is not supported by elan".into())
                }
            },
            match platform {
                zed::Os::Windows => "pc-windows-msvc",
                zed::Os::Mac => "apple-darwin",
                zed::Os::Linux => "unknown-linux-gnu",
            },
            match platform {
                zed::Os::Windows => "zip",
                zed::Os::Mac | zed::Os::Linux => "tar.gz",
            }
        );

        let asset = release
            .assets
            .iter()
            .find(|asset| asset.name == asset_name)
            .ok_or_else(|| format!("No elan asset found for {asset_name}"))?;

        let version_dir = format!("elan-{}", release.version);
        let init_name = match platform {
            zed::Os::Windows => "elan-init.exe",
            zed::Os::Mac | zed::Os::Linux => "elan-init",
        };

        zed::set_language_server_installation_status(
            language_server_id,
            &zed::LanguageServerInstallationStatus::Downloading,
        );
        zed::download_file(
            &asset.download_url,
            &version_dir,
            match platform {
                zed::Os::Windows => zed::DownloadedFileType::Zip,
                zed::Os::Mac | zed::Os::Linux => zed::DownloadedFileType::GzipTar,
            },
        )
        .map_err(|err| format!("Failed to download elan: {err}"))?;

        let cwd = env::current_dir().map_err(|err| format!("Failed to read cwd: {err}"))?;
        let init_path = cwd.join(&version_dir).join(init_name);
        let init_path_str = init_path.to_string_lossy().to_string();

        zed::make_file_executable(&init_path_str)?;
        zed::Command::new(&init_path_str)
            .args([
                "-y",
                "--default-toolchain",
                &format!("leanprover/lean4:{default_toolchain}"),
            ])
            .output()?;

        fs::remove_dir_all(&version_dir).ok();
        Ok(())
    }
}

impl zed::Extension for Lean4Extension {
    fn new() -> Self {
        Self
    }

    fn language_server_command(
        &mut self,
        language_server_id: &zed::LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<zed::Command> {
        let lsp_settings = LspSettings::for_worktree(language_server_id.as_ref(), worktree)?;
        if let Some(command) = Self::configured_command(&lsp_settings) {
            return Ok(command);
        }

        let shell_env = worktree.shell_env();
        let prefers_lake = Self::prefers_lake(worktree);
        let (tool, args) = if prefers_lake {
            ("lake", vec!["serve".into(), "--".into()])
        } else {
            ("lean", vec!["--server".into()])
        };

        if let Some(path) = Self::find_tool(worktree, &shell_env, tool) {
            return Ok(zed::Command {
                command: path,
                args,
                env: vec![],
            });
        }

        let auto_install = lsp_settings
            .settings
            .as_ref()
            .and_then(|settings| settings.pointer("/elan_auto_install"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !auto_install {
            return Err(
                "Lean executable not found. Configure lsp.lean4-lsp.binary.path or enable lsp.lean4-lsp.settings.elan_auto_install."
                    .into(),
            );
        }

        let default_toolchain = lsp_settings
            .settings
            .as_ref()
            .and_then(|settings| settings.pointer("/elan_default_toolchain"))
            .and_then(Value::as_str)
            .unwrap_or("stable");
        Self::install_elan(language_server_id, default_toolchain)?;

        let path = Self::find_tool(worktree, &worktree.shell_env(), tool)
            .ok_or_else(|| format!("Installed elan but could not find {tool} afterwards"))?;

        Ok(zed::Command {
            command: path,
            args,
            env: vec![],
        })
    }

    fn language_server_initialization_options(
        &mut self,
        language_server_id: &zed::LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<Option<Value>> {
        LspSettings::for_worktree(language_server_id.as_ref(), worktree)
            .map(|settings| settings.initialization_options)
    }

    fn language_server_workspace_configuration(
        &mut self,
        language_server_id: &zed::LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<Option<Value>> {
        LspSettings::for_worktree(language_server_id.as_ref(), worktree)
            .map(|settings| settings.settings)
    }
}

zed::register_extension!(Lean4Extension);
