//! Every cache and download directory known by name, in one table.
//!
//! A row is a tool and the places it keeps something it can make or fetch
//! again. Places are templates, so one row serves every system:
//!
//! - `cache:x` is `x` in the system's cache directory (`~/Library/Caches`,
//!   `$XDG_CACHE_HOME`) and in `~/.cache`, which command-line tools use
//!   everywhere;
//! - `~/x` is `x` in the home directory;
//! - `$VAR/x` is `x` in the directory the variable names, when it is set. Tools
//!   that let the user move their cache are listed by that variable too;
//! - `local:x` and `roaming:x` are in `%LOCALAPPDATA%` and `%APPDATA%`.
//!
//! `Safe` means nothing is lost but time. A directory that also holds what a
//! person made or installed by hand is not `Safe`, and the row names only the
//! part of it that comes back. `~/.gem` holds `credentials`, `~/.dotnet` is the
//! SDK itself, `~/.cache/huggingface` the access token: none of them is here.

use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::config::Config;
use crate::rules::CleanupRule;
use crate::scanner::entry::{Category, SafetyLevel, ScannedEntry};

use Category::{
    AppCache, BrowserCache, IdeCache, LlmModels, LogFile, MacosSpecific, MobileBackup,
    PackageCache, SystemJunk,
};
use SafetyLevel::{Caution, Danger, Safe};

struct Known {
    name: &'static str,
    category: Category,
    safety: SafetyLevel,
    places: &'static [&'static str],
}

const fn known(
    name: &'static str,
    category: Category,
    safety: SafetyLevel,
    places: &'static [&'static str],
) -> Known {
    Known {
        name,
        category,
        safety,
        places,
    }
}

#[rustfmt::skip]
const TABLE: &[Known] = &[
    // --- JavaScript ---
    known("npm cache", PackageCache, Safe, &["~/.npm/_cacache", "~/.npm/_npx", "~/.npm/_logs", "local:npm-cache", "$npm_config_cache/_cacache", "$NPM_CONFIG_CACHE/_cacache"]),
    known("Yarn cache", PackageCache, Safe, &["cache:Yarn", "cache:yarn", "local:Yarn/Cache", "$YARN_CACHE_FOLDER", "~/.yarn/berry/cache", "local:Yarn/Berry/cache"]),
    known("pnpm store", PackageCache, Safe, &["~/Library/pnpm/store", "~/.local/share/pnpm/store", "local:pnpm/store", "local:pnpm-cache", "cache:pnpm", "$PNPM_HOME/store", "~/.pnpm-store"]),
    known("Bun cache", PackageCache, Safe, &["~/.bun/install/cache", "$BUN_INSTALL_CACHE_DIR"]),
    known("Deno cache", PackageCache, Safe, &["cache:deno", "local:deno", "$DENO_DIR"]),
    known("Corepack cache", PackageCache, Safe, &["cache:node/corepack"]),
    known("node-gyp headers", PackageCache, Safe, &["cache:node-gyp", "local:node-gyp/Cache", "~/.node-gyp", "~/.electron-gyp"]),
    known("TypeScript type acquisition cache", PackageCache, Safe, &["cache:typescript", "local:Microsoft/TypeScript"]),
    known("Turborepo cache", PackageCache, Safe, &["cache:turbo", "~/.turbo/cache"]),
    known("Nx cache", PackageCache, Safe, &["cache:nx"]),
    known("Prisma engines", PackageCache, Safe, &["cache:prisma"]),
    known("Expo caches", PackageCache, Safe, &["~/.expo/android-apk-cache", "~/.expo/ios-simulator-app-cache", "~/.expo/native-modules-cache", "~/.expo/schema-cache", "~/.expo/template-cache", "~/.expo/versions-cache"]),
    // --- Rust ---
    known("Cargo registry", PackageCache, Safe, &["~/.cargo/registry/cache", "~/.cargo/registry/src", "$CARGO_HOME/registry/cache", "$CARGO_HOME/registry/src"]),
    known("Cargo git dependencies", PackageCache, Safe, &["~/.cargo/git/checkouts", "~/.cargo/git/db", "$CARGO_HOME/git/checkouts", "$CARGO_HOME/git/db"]),
    known("sccache", PackageCache, Safe, &["cache:sccache", "cache:Mozilla.sccache", "local:Mozilla/sccache", "$SCCACHE_DIR"]),
    // --- Go ---
    known("Go module cache", PackageCache, Safe, &["~/go/pkg/mod", "$GOPATH/pkg/mod", "$GOMODCACHE"]),
    known("Go build cache", PackageCache, Safe, &["cache:go-build", "local:go-build", "$GOCACHE"]),
    known("golangci-lint cache", PackageCache, Safe, &["cache:golangci-lint", "local:golangci-lint"]),
    // --- Python ---
    known("pip cache", PackageCache, Safe, &["cache:pip", "local:pip/Cache", "$PIP_CACHE_DIR"]),
    known("uv cache", PackageCache, Safe, &["cache:uv", "local:uv/cache", "$UV_CACHE_DIR"]),
    known("Poetry cache", PackageCache, Safe, &["cache:pypoetry/cache", "cache:pypoetry/artifacts", "local:pypoetry/Cache"]),
    known("PDM cache", PackageCache, Safe, &["cache:pdm", "local:pdm/pdm/Cache"]),
    known("pipenv cache", PackageCache, Safe, &["cache:pipenv", "local:pipenv/pipenv/Cache"]),
    known("pre-commit environments", PackageCache, Safe, &["cache:pre-commit", "cache:prek"]),
    known("pyenv downloads", PackageCache, Safe, &["~/.pyenv/cache"]),
    known("Conda packages", PackageCache, Safe, &["~/.conda/pkgs"]),
    known("Ruff and mypy caches", PackageCache, Safe, &["cache:ruff", "cache:mypy"]),
    known("Keras datasets and models", PackageCache, Caution, &["~/.keras/datasets", "~/.keras/models"]),
    // --- Java, Kotlin, Android ---
    // Holds what `mvn install` put there too, which no server has.
    known("Maven repository", PackageCache, Caution, &["~/.m2/repository"]),
    known("Maven wrapper distributions", PackageCache, Safe, &["~/.m2/wrapper/dists"]),
    known("Gradle caches", PackageCache, Safe, &["~/.gradle/caches", "~/.gradle/native", "~/.gradle/wrapper/dists", "$GRADLE_USER_HOME/caches", "$GRADLE_USER_HOME/wrapper/dists"]),
    known("Gradle daemon logs", LogFile, Safe, &["~/.gradle/daemon"]),
    known("Android build cache", PackageCache, Safe, &["~/.android/build-cache", "~/.android/cache"]),
    known("Coursier cache", PackageCache, Safe, &["cache:coursier", "cache:Coursier", "local:Coursier/cache"]),
    known("Ivy cache", PackageCache, Safe, &["~/.ivy2/cache"]),
    known("SDKMAN archives", PackageCache, Safe, &["~/.sdkman/archives", "~/.sdkman/tmp"]),
    // --- .NET ---
    known("NuGet packages", PackageCache, Safe, &["~/.nuget/packages", "$NUGET_PACKAGES", "~/.local/share/NuGet/http-cache", "~/.local/share/NuGet/v3-cache", "local:NuGet/v3-cache", "local:NuGet/http-cache"]),
    // --- Ruby, PHP ---
    known("RubyGems specs", PackageCache, Safe, &["~/.gem/specs"]),
    known("Bundler cache", PackageCache, Safe, &["~/.bundle/cache"]),
    known("rbenv downloads", PackageCache, Safe, &["~/.rbenv/cache"]),
    known("CocoaPods cache", PackageCache, Safe, &["cache:CocoaPods"]),
    // Cloning every podspec again takes minutes.
    known("CocoaPods spec repos", PackageCache, Caution, &["~/.cocoapods/repos"]),
    known("Composer cache", PackageCache, Safe, &["~/.composer/cache", "cache:composer", "local:Composer"]),
    // --- C, C++, Zig, Bazel, Nix ---
    known("ccache", PackageCache, Safe, &["cache:ccache", "~/.ccache", "local:ccache", "$CCACHE_DIR"]),
    known("Bazel cache", PackageCache, Safe, &["cache:bazel", "cache:bazelisk"]),
    known("Zig global cache", PackageCache, Safe, &["cache:zig", "local:zig"]),
    known("vcpkg archives", PackageCache, Safe, &["cache:vcpkg/archives", "local:vcpkg/archives", "local:vcpkg/downloads"]),
    known("Conan packages", PackageCache, Caution, &["~/.conan2/p"]),
    // --- Swift, Dart, other languages ---
    known("Swift PM cache", PackageCache, Safe, &["cache:org.swift.swiftpm"]),
    known("Carthage cache", PackageCache, Safe, &["cache:org.carthage.CarthageKit"]),
    // `hosted` only: `global_packages` and `bin` are tools installed with
    // `dart pub global activate`, which nothing reinstalls on its own.
    known("Dart pub cache", PackageCache, Safe, &["~/.pub-cache/hosted", "~/.pub-cache/git", "local:Pub/Cache/hosted", "$PUB_CACHE/hosted"]),
    known("Dart analysis server", PackageCache, Safe, &["~/.dartServer"]),
    known("Cabal packages", PackageCache, Safe, &["~/.cabal/packages", "cache:cabal/packages"]),
    known("Hex packages", PackageCache, Safe, &["~/.hex/packages", "cache:rebar3/hex"]),
    known("opam downloads", PackageCache, Safe, &["~/.opam/download-cache"]),
    known("Julia compiled code", PackageCache, Safe, &["~/.julia/compiled"]),
    // --- Tool managers ---
    // `~/.local/share/mise` is not here: `toolchain.rs` goes through it version
    // by version, so the tools in use survive.
    known("mise cache", PackageCache, Safe, &["cache:mise", "$MISE_CACHE_DIR"]),
    known("asdf downloads", PackageCache, Safe, &["~/.asdf/downloads"]),
    known("Homebrew downloads", PackageCache, Safe, &["cache:Homebrew", "$HOMEBREW_CACHE"]),
    known("Scoop downloads", PackageCache, Safe, &["~/scoop/cache"]),
    known("winget downloads", PackageCache, Safe, &["local:Temp/WinGet"]),
    // --- Cloud and infrastructure ---
    known("gcloud logs and cache", PackageCache, Safe, &["cache:gcloud", "~/.config/gcloud/logs"]),
    known("AWS CLI cache", PackageCache, Safe, &["~/.aws/cli/cache"]),
    known("Azure CLI caches", PackageCache, Safe, &["~/.azure/commands", "~/.azure/logs"]),
    known("Terraform plugin cache", PackageCache, Safe, &["~/.terraform.d/plugin-cache", "$TF_PLUGIN_CACHE_DIR"]),
    known("Helm cache", PackageCache, Safe, &["cache:helm", "local:Temp/helm"]),
    known("kubectl discovery cache", PackageCache, Safe, &["~/.kube/cache/discovery", "~/.kube/cache/http"]),
    known("Minikube cache", PackageCache, Safe, &["~/.minikube/cache"]),
    known("Docker buildx cache", PackageCache, Safe, &["~/.docker/buildx/cache", "~/.docker/desktop/cache"]),
    known("Podman cache", Category::Docker, Safe, &["cache:containers"]),
    known("Lima images", Category::Docker, Safe, &["cache:lima", "cache:colima"]),
    known("Vagrant temporary boxes", Category::Docker, Safe, &["~/.vagrant.d/tmp"]),
    // --- Browsers and runtimes that test tools download ---
    known("Playwright browsers", PackageCache, Safe, &["cache:ms-playwright", "local:ms-playwright", "cache:ms-playwright-mcp", "$PLAYWRIGHT_BROWSERS_PATH"]),
    known("Puppeteer browsers", PackageCache, Safe, &["cache:puppeteer", "$PUPPETEER_CACHE_DIR"]),
    known("Cypress binaries", PackageCache, Safe, &["cache:Cypress", "local:Cypress/Cache"]),
    known("Selenium drivers", PackageCache, Safe, &["cache:selenium"]),
    known("Electron downloads", PackageCache, Safe, &["cache:electron", "cache:electron-builder", "local:electron/Cache", "local:electron-builder/Cache"]),
    known("ferridriver bytecode cache", PackageCache, Safe, &["cache:ferridriver/bytecode"]),
    // --- Models and agents ---
    known("Hugging Face models and datasets", LlmModels, Caution, &["cache:huggingface/hub", "cache:huggingface/datasets", "cache:huggingface/xet", "cache:huggingface/assets", "$HF_HOME/hub", "$HF_HOME/datasets", "$HF_HOME/xet", "$HF_HUB_CACHE"]),
    known("llama.cpp models", LlmModels, Caution, &["cache:llama.cpp"]),
    known("Whisper models", LlmModels, Caution, &["cache:whisper"]),
    known("PyTorch hub", LlmModels, Caution, &["cache:torch", "$TORCH_HOME"]),
    known("ModelScope models", LlmModels, Caution, &["cache:modelscope"]),
    known("Kaggle downloads", LlmModels, Caution, &["cache:kagglehub", "~/.kaggle/cache"]),
    known("vLLM cache", LlmModels, Safe, &["cache:vllm"]),
    known("Triton cache", LlmModels, Safe, &["~/.triton/cache"]),
    known("NLTK, spaCy and tiktoken data", LlmModels, Safe, &["cache:tiktoken", "cache:spacy", "~/nltk_data"]),
    known("Weights & Biases cache", LlmModels, Safe, &["cache:wandb"]),
    known("GPT4All models", LlmModels, Caution, &["cache:gpt4all"]),
    known("LM Studio models", LlmModels, Caution, &["cache:lm-studio/models", "~/.lmstudio/models"]),
    known("Jan models", LlmModels, Caution, &["~/jan/models", "~/.jan/models"]),
    // The apps' own data has the chats in it.
    known("LLM desktop app data (chats)", LlmModels, Danger, &["~/Library/Application Support/LM Studio", "~/Library/Application Support/nomic.ai", "~/Library/Application Support/Jan", "~/.local/share/nomic.ai", "roaming:LM Studio", "local:nomic.ai", "roaming:Jan"]),
    known("Agent browser downloads", Category::AiTools, Caution, &["~/.agent-browser/browsers", "cache:chrome-devtools-mcp"]),
    known("Codex runtimes", Category::AiTools, Safe, &["cache:codex-runtimes"]),
    // --- Editors ---
    known("Xcode caches", IdeCache, Safe, &["cache:com.apple.dt.Xcode", "~/Library/Developer/Xcode/Products", "~/Library/Developer/Xcode/DocumentationIndex", "~/Library/Developer/Xcode/DocumentationCache", "~/Library/Developer/Xcode/UserData/IB Support", "~/Library/Developer/CoreSimulator/Caches", "~/Library/Developer/XCPGDevices", "~/Library/Developer/XCTestDevices"]),
    known("Zed cache", IdeCache, Safe, &["cache:dev.zed.Zed", "cache:Zed", "cache:zed", "~/Library/Application Support/Zed/node/cache"]),
    known("Sublime Text cache", IdeCache, Safe, &["cache:com.sublimetext.4", "cache:sublime-text", "local:Sublime Text/Cache"]),
    known("Neovim cache", IdeCache, Safe, &["cache:nvim", "local:Temp/nvim"]),
    // --- Browsers ---
    known("Chrome cache", BrowserCache, Safe, &["cache:Google/Chrome", "cache:google-chrome", "cache:chromium", "cache:Chromium"]),
    known("Firefox cache", BrowserCache, Safe, &["cache:Firefox", "cache:mozilla/firefox", "local:Mozilla/Firefox/Profiles"]),
    known("Safari cache", BrowserCache, Safe, &["cache:com.apple.Safari"]),
    known("Arc cache", BrowserCache, Safe, &["cache:company.thebrowser.Browser", "cache:Arc"]),
    known("Dia cache", BrowserCache, Safe, &["cache:company.thebrowser.dia", "cache:Dia"]),
    known("Brave cache", BrowserCache, Safe, &["cache:BraveSoftware/Brave-Browser"]),
    known("Microsoft Edge cache", BrowserCache, Safe, &["cache:Microsoft Edge", "cache:microsoft-edge"]),
    known("Opera cache", BrowserCache, Safe, &["cache:com.operasoftware.Opera", "cache:opera"]),
    known("Vivaldi cache", BrowserCache, Safe, &["cache:Vivaldi", "cache:vivaldi"]),
    known("Zen cache", BrowserCache, Safe, &["cache:zen"]),
    // --- Apps ---
    known("Microsoft Teams", AppCache, Safe, &["cache:com.microsoft.teams2", "cache:ms-teams"]),
    known("Spotify", AppCache, Safe, &["cache:com.spotify.client", "cache:spotify", "local:Spotify/Storage", "local:Spotify/Data"]),
    known("Zoom", AppCache, Safe, &["cache:us.zoom.xos", "cache:zoom"]),
    known("Telegram", AppCache, Safe, &["cache:ru.keepcoder.Telegram", "cache:TelegramDesktop"]),
    known("WhatsApp", AppCache, Safe, &["cache:net.whatsapp.WhatsApp"]),
    known("Figma", AppCache, Safe, &["cache:com.figma.Desktop", "cache:com.figma.agent"]),
    known("Notion", AppCache, Safe, &["cache:notion.id"]),
    known("Linear", AppCache, Safe, &["cache:com.linear"]),
    known("1Password", AppCache, Safe, &["cache:com.1password.1password"]),
    known("Postman", AppCache, Safe, &["cache:com.postmanlabs.mac"]),
    known("Docker Desktop", AppCache, Safe, &["cache:com.docker.docker"]),
    known("Obsidian", AppCache, Safe, &["cache:md.obsidian"]),
    known("Canva", AppCache, Safe, &["cache:com.canva.CanvaDesktop"]),
    known("Grammarly", AppCache, Safe, &["cache:com.grammarly.ProjectLlama"]),
    known("Raycast", AppCache, Safe, &["cache:com.raycast.macos"]),
    known("Unity editor cache", AppCache, Safe, &["cache:com.unity3d.UnityEditor", "~/Library/Unity/cache", "local:Unity/cache"]),
    known("Steam caches", AppCache, Safe, &["cache:com.valvesoftware.steam", "~/Library/Application Support/Steam/steamapps/shadercache", "~/Library/Application Support/Steam/appcache/httpcache", "~/.local/share/Steam/steamapps/shadercache", "local:Steam/htmlcache"]),
    known("Epic Games Launcher cache", AppCache, Safe, &["cache:com.epicgames.EpicGamesLauncher", "local:EpicGamesLauncher/Saved/webcache"]),
    known("Shader caches", AppCache, Safe, &["cache:mesa_shader_cache", "cache:mesa_shader_cache_db", "cache:nvidia", "~/.nv/ComputeCache", "cache:radv_builtin_shaders", "local:NVIDIA/DXCache", "local:NVIDIA/GLCache", "local:AMD/DxCache", "local:D3DSCache"]),
    known("Thumbnails and font cache", AppCache, Safe, &["cache:thumbnails", "cache:fontconfig", "cache:man"]),
    known("AUR helper caches", PackageCache, Safe, &["cache:paru", "cache:yay"]),
    // --- macOS ---
    known("Apple Music cache", MacosSpecific, Safe, &["cache:com.apple.Music"]),
    known("Podcasts cache", MacosSpecific, Safe, &["cache:com.apple.podcasts"]),
    known("iMessage cache", MacosSpecific, Safe, &["~/Library/Messages/Caches"]),
    known("iMessage attachments", MacosSpecific, Danger, &["~/Library/Messages/Attachments"]),
    known("Apple Maps cache", MacosSpecific, Safe, &["cache:GeoServices", "cache:com.apple.Maps"]),
    known("Speech and Siri cache", MacosSpecific, Safe, &["cache:com.apple.SpeechRecognitionCore", "cache:VoiceServices", "cache:com.apple.parsec", "cache:com.apple.parsecd"]),
    known("iCloud sync cache", MacosSpecific, Safe, &["cache:com.apple.bird", "cache:CloudKit"]),
    known("iMovie, Final Cut, Logic and GarageBand caches", MacosSpecific, Safe, &["cache:com.apple.iMovieApp", "cache:com.apple.FinalCut", "cache:com.apple.logic10", "cache:com.apple.garageband10"]),
    known("GarageBand and Logic libraries", MacosSpecific, Danger, &["~/Library/Application Support/GarageBand", "~/Library/Application Support/Logic"]),
    known("Apple audio loops", MacosSpecific, Caution, &["~/Library/Audio/Apple Loops"]),
    known("App Store and update downloads", SystemJunk, Safe, &["cache:com.apple.appstore", "cache:com.apple.appstoreagent", "cache:com.apple.SoftwareUpdate", "~/Library/iTunes/iPhone Software Updates", "~/Library/iTunes/iPad Software Updates"]),
    known("QuickLook, network and Mail caches", SystemJunk, Safe, &["cache:com.apple.QuickLook.thumbnailcache", "cache:com.apple.quicklookd", "cache:com.apple.nsurlsessiond", "cache:com.apple.mail"]),
    known("Mail downloads", SystemJunk, Caution, &["~/Library/Containers/com.apple.mail/Data/Library/Mail Downloads"]),
    // Window positions, and in some apps the text of documents never saved.
    known("Saved application state", SystemJunk, Caution, &["~/Library/Saved Application State"]),
    known("Xcode device support", MobileBackup, Safe, &["~/Library/Developer/Xcode/iOS DeviceSupport", "~/Library/Developer/Xcode/watchOS DeviceSupport", "~/Library/Developer/Xcode/tvOS DeviceSupport", "~/Library/Developer/Xcode/visionOS DeviceSupport", "~/Library/Developer/Xcode/macOS DeviceSupport", "~/Library/Developer/Shared/Documentation/DocSets"]),
    // --- Windows ---
    known("Crash dumps and error reports", SystemJunk, Safe, &["local:CrashDumps", "local:Microsoft/Windows/WER"]),
    known("Internet cache", SystemJunk, Safe, &["local:Microsoft/Windows/INetCache"]),
];

/// Where the templates' roots are on this machine.
struct Roots {
    home: PathBuf,
    caches: Vec<PathBuf>,
    local: Option<PathBuf>,
    roaming: Option<PathBuf>,
    var: fn(&str) -> Option<PathBuf>,
}

impl Roots {
    fn here() -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        Self {
            caches: cache_roots(),
            local: dirs::data_local_dir().filter(|_| cfg!(windows)),
            roaming: dirs::config_dir().filter(|_| cfg!(windows)),
            home,
            var: |name| std::env::var_os(name).map(PathBuf::from),
        }
    }

    fn resolve(&self, place: &str) -> Vec<PathBuf> {
        let under = |root: &Option<PathBuf>, rest: &str| {
            root.iter().map(|r| r.join(rest)).collect::<Vec<_>>()
        };
        if let Some(rest) = place.strip_prefix("cache:") {
            self.caches.iter().map(|c| c.join(rest)).collect()
        } else if let Some(rest) = place.strip_prefix("local:") {
            under(&self.local, rest)
        } else if let Some(rest) = place.strip_prefix("roaming:") {
            under(&self.roaming, rest)
        } else if let Some(rest) = place.strip_prefix('$') {
            let (name, rest) = rest.split_once('/').unwrap_or((rest, ""));
            // `GOCACHE=off` and the like name no directory.
            (self.var)(name)
                .filter(|dir| dir.is_absolute())
                .map(|dir| if rest.is_empty() { dir } else { dir.join(rest) })
                .into_iter()
                .collect()
        } else {
            vec![self.home.join(place.trim_start_matches("~/"))]
        }
    }

    fn places<'a>(&'a self, row: &'a Known) -> impl Iterator<Item = PathBuf> + 'a {
        row.places.iter().flat_map(|place| self.resolve(place))
    }
}

/// The system's cache directory, and `~/.cache` where that is another one.
///
/// Windows has no cache directory: `%LOCALAPPDATA%` is where programs keep all
/// that belongs to this machine, whole browser profiles included.
pub fn cache_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = dirs::cache_dir()
        .filter(|_| !cfg!(windows))
        .into_iter()
        .chain(dirs::home_dir().map(|h| h.join(".cache")))
        .collect();
    roots.dedup();
    roots
}

/// Every path the table names on this machine, whether it exists or not.
pub fn all_places() -> Vec<PathBuf> {
    let roots = Roots::here();
    TABLE.iter().flat_map(|row| roots.places(row)).collect()
}

/// The directories of one category.
struct KnownDirsRule(Category);

impl CleanupRule for KnownDirsRule {
    fn name(&self) -> &'static str {
        match self.0 {
            PackageCache => "Package manager caches",
            LlmModels => "Model caches",
            BrowserCache => "Browser caches",
            IdeCache => "Editor caches",
            AppCache => "App caches",
            _ => "Known caches",
        }
    }

    fn category(&self) -> Category {
        self.0
    }

    fn scan(&self, _config: &Config) -> Vec<ScannedEntry> {
        scan(&Roots::here(), self.0)
    }
}

fn scan(roots: &Roots, category: Category) -> Vec<ScannedEntry> {
    let mut found: Vec<(PathBuf, &Known)> = TABLE
        .iter()
        .filter(|row| row.category == category)
        .flat_map(|row| roots.places(row).map(move |path| (path, row)))
        .collect();
    // Two templates can name one directory: a variable set to the default, or
    // `Yarn` and `yarn` where names ignore case.
    let mut seen = rustc_hash::FxHashSet::default();
    found.retain(|(path, _)| is_real_dir(path) && seen.insert(identity(path)));

    found
        .into_par_iter()
        .filter_map(|(path, row)| ScannedEntry::measured(path, row.category, row.safety, row.name))
        .collect()
}

fn is_real_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}

fn identity(path: &Path) -> PathBuf {
    crate::sys::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub fn rules() -> Vec<Box<dyn CleanupRule>> {
    let mut categories: Vec<Category> = Vec::new();
    for row in TABLE {
        if !categories.contains(&row.category) {
            categories.push(row.category);
        }
    }
    categories
        .into_iter()
        .map(|c| Box::new(KnownDirsRule(c)) as Box<dyn CleanupRule>)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots(home: &Path) -> Roots {
        Roots {
            home: home.to_path_buf(),
            caches: vec![home.join("Library/Caches"), home.join(".cache")],
            local: Some(home.join("AppData/Local")),
            roaming: None,
            var: |name| match name {
                "GOCACHE" => Some(PathBuf::from("off")),
                "CARGO_HOME" => Some(std::env::temp_dir().join("cargo-home")),
                _ => None,
            },
        }
    }

    #[test]
    fn templates_resolve_to_every_place_and_nowhere_else() {
        let home = std::env::temp_dir().join("me");
        let r = roots(&home);
        assert_eq!(
            r.resolve("cache:pip"),
            [home.join("Library/Caches/pip"), home.join(".cache/pip")]
        );
        assert_eq!(r.resolve("~/.npm/_npx"), [home.join(".npm/_npx")]);
        assert_eq!(
            r.resolve("$CARGO_HOME/git/db"),
            [std::env::temp_dir().join("cargo-home/git/db")]
        );
        assert_eq!(r.resolve("$GOCACHE"), Vec::<PathBuf>::new());
        assert_eq!(r.resolve("$UNSET/x"), Vec::<PathBuf>::new());
        assert_eq!(r.resolve("roaming:Jan"), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_directory_two_templates_name_is_found_once() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = tmp.path().join(".cache/pnpm");
        std::fs::create_dir_all(&store).expect("dir");
        std::fs::write(store.join("blob"), vec![1u8; 8192]).expect("file");
        let mut r = roots(tmp.path());
        r.caches = vec![tmp.path().join(".cache"), tmp.path().join("./.cache")];
        assert_eq!(scan(&r, PackageCache).len(), 1);
    }

    #[test]
    fn no_place_is_listed_twice_and_every_template_is_understood() {
        let mut seen = rustc_hash::FxHashSet::default();
        for row in TABLE {
            assert!(!row.places.is_empty(), "{} has no place", row.name);
            for place in row.places {
                assert!(seen.insert(*place), "{place} is listed twice");
                assert!(
                    ["cache:", "local:", "roaming:", "~/", "$"]
                        .iter()
                        .any(|p| place.starts_with(p)),
                    "{place}"
                );
            }
        }
    }

    #[test]
    fn no_row_names_a_directory_that_keeps_credentials_or_settings() {
        for place in TABLE.iter().flat_map(|row| row.places) {
            for kept in [
                "~/.gem",
                "~/.dotnet",
                "~/.cargo",
                "~/.npm",
                "~/.aws",
                "~/.azure",
                "~/.kube",
                "~/.docker",
                "~/.gradle",
                "~/.m2",
                "~/.codex",
                "~/.claude",
                "cache:huggingface",
                "$CARGO_HOME",
                "$HF_HOME",
                "$GRADLE_USER_HOME",
            ] {
                assert_ne!(*place, kept);
            }
        }
    }
}
