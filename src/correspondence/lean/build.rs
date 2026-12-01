use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Output},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ObjectId;

use super::{LeanError, Name, Result};

const TOOLCHAIN_FILE: &str = "lean-toolchain";
const CONFIG_FILE: &str = "lakefile.toml";

/// One of the installed Lean profiles supported by the helper.
pub struct LeanToolchain {
    root: PathBuf,
    version: String,
    commit: String,
    lean: ObjectId,
    lake: ObjectId,
}

impl LeanToolchain {
    /// Opens the exact installed distribution without invoking elan or installing software.
    pub fn open(root: &Path) -> Result<Self> {
        let root = root.canonicalize().map_err(|source| io_error(root, source))?;
        let bin = root.join("bin");
        let lean = hash_file(&bin.join("lean"))?;
        let lake = hash_file(&bin.join("lake"))?;
        let version = tool_output(&mut command(&root, "lean").arg("--short-version"), "lean")?;
        let commit = tool_output(&mut command(&root, "lean").arg("--githash"), "lean")?;
        let text = |output: Output| String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let version = text(version);
        let commit = text(commit);
        if !matches!(
            (version.as_str(), commit.as_str()),
            ("4.35.0", "eb6cafb7290e8bd5f2937522d8d804f58f02bafc")
                | ("4.36.0", "611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9")
        ) {
            return Err(LeanError::Unsupported(format!("Lean {version} ({commit})")));
        }
        Ok(Self { root, version, commit, lean, lake })
    }

    pub(super) fn command(&self, program: &str) -> Command {
        command(&self.root, program)
    }

    fn verify(&self) -> Result<()> {
        for (program, expected) in [("lean", self.lean), ("lake", self.lake)] {
            let path = self.root.join("bin").join(program);
            if hash_file(&path).ok() != Some(expected) {
                return Err(LeanError::Stale(format!("installed {program} has changed")));
            }
        }
        Ok(())
    }
}

fn command(root: &Path, program: &str) -> Command {
    let bin = root.join("bin");
    let mut command = Command::new(bin.join(program));
    command.env_clear()
        .env("PATH", &bin)
        .env("LEAN_SYSROOT", root)
        .env("LEAN_NUM_THREADS", "2");
    for key in ["TMPDIR", "TMP", "TEMP"] {
        if let Some(value) = env::var_os(key) {
            command.env(key, value);
        }
    }
    command
}

/// The file and toolchain identities captured by a successful, isolated Lake build.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BuildReceipt {
    schema: u32,
    version: String,
    commit: String,
    lean: ObjectId,
    lake: ObjectId,
    build_id: String,
    sources: BTreeMap<PathBuf, ObjectId>,
    artifacts: BTreeMap<PathBuf, ObjectId>,
}

impl BuildReceipt {
    pub(super) fn toolchain_fingerprint(&self) -> String {
        format!("{}:{}:{}:{}", self.version, self.commit, self.lean, self.lake)
    }

    /// Returns paths relative to the build's Lean library directory and their exact byte hashes.
    pub fn artifacts(&self) -> &BTreeMap<PathBuf, ObjectId> {
        &self.artifacts
    }

    /// Returns paths relative to the package root and their exact byte hashes.
    pub fn sources(&self) -> &BTreeMap<PathBuf, ObjectId> {
        &self.sources
    }

    /// Resolves the isolated Lean library directory for this receipt.
    pub fn library_dir(&self, base: &Path) -> Result<PathBuf> {
        if !self.build_id.starts_with("build-") || self.build_id.len() != 12
            || !self.build_id[6..].bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return Err(LeanError::Stale("invalid build directory identifier".into()));
        }
        let root = checked_directory(&base.join(".lake"))?;
        let build_root = checked_directory(&root.join("kyogo"))?;
        let directory = checked_directory(&build_root.join(&self.build_id))?;
        checked_directory(&directory.join("lib"))
    }

    pub(super) fn copy_library(&self, lib: &Path, into: &Path) -> Result<()> {
        fs::create_dir(into).map_err(|source| io_error(into, source))?;
        for (path, expected) in &self.artifacts {
            let bytes = read_file(&lib.join(path)).map_err(stale)?;
            if ObjectId::digest(&bytes) != *expected {
                return Err(LeanError::Stale(format!("artifact changed: {}", path.display())));
            }
            let path = into.join(path);
            let parent = path.parent().expect("artifact has a parent");
            fs::create_dir_all(parent).map_err(|source| io_error(parent, source))?;
            fs::write(&path, bytes).map_err(|source| io_error(&path, source))?;
        }
        Ok(())
    }

    pub(super) fn verify(
        &self, base: &Path, toolchain: &LeanToolchain,
    ) -> Result<(PathBuf, BTreeMap<PathBuf, Vec<u8>>)> {
        if self.schema != 1 || self.version != toolchain.version || self.commit != toolchain.commit
            || self.lean != toolchain.lean || self.lake != toolchain.lake
        {
            return Err(LeanError::Stale("toolchain or receipt version changed".into()));
        }
        toolchain.verify()?;
        let (_, sources) = read_sources(base, toolchain)
            .map_err(|error| LeanError::Stale(error.to_string()))?;
        check_manifest("source", &self.sources, &source_hashes(&sources))?;
        let lib = self.library_dir(base)?;
        check_manifest("artifact", &self.artifacts, &hash_artifacts(&lib).map_err(stale)?)?;
        Ok((lib, sources))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LakeConfig {
    name: String,
    #[serde(default)]
    default_targets: Vec<String>,
    #[serde(rename = "lean_lib")]
    lean_lib: Vec<LeanLib>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LeanLib {
    name: String,
}

type Sources = BTreeMap<PathBuf, Vec<u8>>;

fn read_sources(base: &Path, toolchain: &LeanToolchain) -> Result<(Vec<String>, Sources)> {
    let config = read_file(&base.join(CONFIG_FILE))?;
    let toolchain_file = read_file(&base.join(TOOLCHAIN_FILE))?;
    let expected = format!("leanprover/lean4:v{}", toolchain.version);
    if text(&toolchain_file)?.trim() != expected {
        return Err(LeanError::Unsupported(format!("{TOOLCHAIN_FILE} must select {expected}")));
    }
    let config_dto: LakeConfig = toml::from_str(text(&config)?)
        .map_err(|error| LeanError::Unsupported(error.to_string()))?;
    let [lib] = config_dto.lean_lib.as_slice() else {
        return Err(LeanError::Unsupported("expected one [[lean_lib]]".into()));
    };
    if Name::from_dotted(&config_dto.name).module_path().is_none()
        || lib.name.contains('.')
        || Name::from_dotted(&lib.name).module_path().is_none()
        || ["Init", "Lean", "Std", "Lake"].contains(&lib.name.as_str())
    {
        return Err(LeanError::Unsupported("invalid package or library name".into()));
    }

    let mut sources = BTreeMap::new();
    let tree = PathBuf::from(&lib.name);
    match base.join(&tree).symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error(&base.join(&tree), error)),
        Ok(meta) if meta.is_dir() => walk(base, &tree, |path| {
            if path.extension().is_some_and(|ext| ext == "lean") {
                sources.insert(path.to_owned(), read_file(&base.join(path))?);
            }
            Ok(())
        })?,
        Ok(_) => return Err(LeanError::Unsupported(format!("invalid module directory {}", tree.display()))),
    }
    let root = PathBuf::from(format!("{}.lean", lib.name));
    sources.insert(root.clone(), read_file(&base.join(&root))?);
    let modules: Vec<_> = sources.keys().map(|path| {
        let stem = path.with_extension("");
        let name = stem.iter().map(|part| part.to_str().unwrap_or("")).collect::<Vec<_>>().join(".");
        let valid = Name::from_dotted(&name).module_path().is_some_and(|module| module == stem);
        if !valid {
            return Err(LeanError::Unsupported(format!("module path {}", path.display())));
        }
        Ok(name)
    }).collect::<Result<_>>()?;
    if config_dto.default_targets.iter().any(|target| !modules.contains(target)) {
        return Err(LeanError::Unsupported("defaultTargets must name local modules or the library".into()));
    }
    sources.insert(CONFIG_FILE.into(), config);
    sources.insert(TOOLCHAIN_FILE.into(), toolchain_file);
    Ok((modules, sources))
}

/// Builds the restricted package in a fresh directory and records the source and artifact bytes.
/// The observation path consumes this receipt and performs no builds.
pub fn build(base: &Path, toolchain: &LeanToolchain) -> Result<BuildReceipt> {
    let base = base.canonicalize().map_err(|source| io_error(base, source))?;
    toolchain.verify()?;
    let (modules, sources) = read_sources(&base, toolchain)?;
    let expected = source_hashes(&sources);
    let lake = make_directory(&base.join(".lake"))?;
    let builds = make_directory(&lake.join("kyogo"))?;
    let staging = tempfile::Builder::new().prefix("build-").rand_bytes(6).tempdir_in(&builds)
        .map_err(|source| io_error(&builds, source))?;
    let project = staging.path().join("project");
    for (path, bytes) in &sources {
        let path = project.join(path);
        let parent = path.parent().expect("staged file has a parent");
        fs::create_dir_all(parent).map_err(|source| io_error(parent, source))?;
        fs::write(&path, bytes).map_err(|source| io_error(&path, source))?;
    }

    let mut lake = toolchain.command("lake");
    lake.current_dir(&project).args(["--no-cache", "--rehash", "build"])
        .args(modules.iter().map(|module| format!("+{module}:olean")));
    tool_output(&mut lake, "lake build")?;

    let lib = staging.path().join("lib");
    fs::rename(project.join(".lake/build/lib/lean"), &lib).map_err(|source| io_error(&lib, source))?;
    fs::remove_dir_all(&project).map_err(|source| io_error(&project, source))?;
    let artifacts = hash_artifacts(&lib)?;
    for module in modules {
        let olean = Name::from_dotted(&module).module_path().unwrap().with_extension("olean");
        if !artifacts.contains_key(&olean) {
            return Err(LeanError::Stale(format!("missing Lake output {}", olean.display())));
        }
    }
    let (_, current) = read_sources(&base, toolchain).map_err(stale)?;
    check_manifest("source", &expected, &source_hashes(&current))?;
    toolchain.verify()?;
    let build_id = staging.path().file_name().unwrap().to_str().unwrap().to_owned();
    let _ = staging.keep();
    Ok(BuildReceipt {
        schema: 1, version: toolchain.version.clone(), commit: toolchain.commit.clone(),
        lean: toolchain.lean, lake: toolchain.lake, build_id, sources: expected, artifacts,
    })
}

fn source_hashes(sources: &Sources) -> BTreeMap<PathBuf, ObjectId> {
    sources.iter().map(|(path, bytes)| (path.clone(), ObjectId::digest(bytes))).collect()
}

fn hash_artifacts(lib: &Path) -> Result<BTreeMap<PathBuf, ObjectId>> {
    let mut artifacts = BTreeMap::new();
    walk(lib, Path::new(""), |path| {
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        if [".olean", ".olean.server", ".olean.private", ".ir", ".ir.sig"]
            .iter().any(|suffix| name.ends_with(suffix))
        {
            artifacts.insert(path.to_owned(), hash_file(&lib.join(path))?);
        }
        Ok(())
    })?;
    Ok(artifacts)
}

fn check_manifest(
    kind: &str, expected: &BTreeMap<PathBuf, ObjectId>, current: &BTreeMap<PathBuf, ObjectId>,
) -> Result<()> {
    for path in expected.keys().chain(current.keys()) {
        if expected.get(path) != current.get(path) {
            return Err(LeanError::Stale(format!("{kind} changed: {}", path.display())));
        }
    }
    Ok(())
}

fn walk(base: &Path, path: &Path, mut visit: impl FnMut(&Path) -> Result<()>) -> Result<()> {
    let mut pending = vec![path.to_owned()];
    while let Some(path) = pending.pop() {
        let absolute = base.join(&path);
        let meta = absolute.symlink_metadata().map_err(|source| io_error(&absolute, source))?;
        if meta.is_dir() {
            for entry in fs::read_dir(&absolute).map_err(|source| io_error(&absolute, source))? {
                let entry = entry.map_err(|source| io_error(&absolute, source))?;
                pending.push(path.join(entry.file_name()));
            }
        } else if meta.is_file() {
            visit(&path)?;
        } else {
            return Err(LeanError::Unsupported(format!("non-regular path {}", absolute.display())));
        }
    }
    Ok(())
}

fn make_directory(path: &Path) -> Result<PathBuf> {
    match fs::create_dir(path) {
        Ok(()) => Ok(path.into()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => checked_directory(path),
        Err(error) => Err(io_error(path, error)),
    }
}

fn checked_directory(path: &Path) -> Result<PathBuf> {
    if !path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return Err(LeanError::Stale(format!("missing or redirected directory {}", path.display())));
    }
    Ok(path.into())
}

fn read_file(path: &Path) -> Result<Vec<u8>> {
    regular_file(path)?;
    fs::read(path).map_err(|source| io_error(path, source))
}

fn hash_file(path: &Path) -> Result<ObjectId> {
    regular_file(path)?;
    let mut file = fs::File::open(path).map_err(|source| io_error(path, source))?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let n = file.read(&mut buffer).map_err(|source| io_error(path, source))?;
        if n == 0 {
            return Ok(ObjectId::from_sha256(hash.finalize().into()));
        }
        hash.update(&buffer[..n]);
    }
}

fn regular_file(path: &Path) -> Result<()> {
    let meta = path.symlink_metadata().map_err(|source| io_error(path, source))?;
    if !meta.is_file() {
        return Err(LeanError::Unsupported(format!("non-regular file {}", path.display())));
    }
    Ok(())
}

fn text(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|error| LeanError::Unsupported(error.to_string()))
}

pub(super) fn stale(error: LeanError) -> LeanError {
    LeanError::Stale(error.to_string())
}

pub(super) fn io_error(path: &Path, source: io::Error) -> LeanError {
    LeanError::Io { path: path.into(), source }
}

pub(super) fn tool_output(command: &mut Command, program: &str) -> Result<Output> {
    let output = command.output().map_err(|source| io_error(Path::new(command.get_program()), source))?;
    if !output.status.success() {
        let diagnostics = [output.stdout.as_slice(), output.stderr.as_slice()].concat();
        return Err(LeanError::Process {
            program: program.into(),
            diagnostics: String::from_utf8_lossy(&diagnostics).into_owned(),
        });
    }
    Ok(output)
}
