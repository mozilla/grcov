use chrono::{DateTime, Utc};
use log::warn;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::{btree_map, BTreeMap};
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tera::{Context, Kwargs, State, Tera};

use crate::defs::*;

impl HtmlStats {
    #[inline(always)]
    pub fn add(&mut self, stats: &Self) {
        self.total_lines += stats.total_lines;
        self.covered_lines += stats.covered_lines;
        self.total_funs += stats.total_funs;
        self.covered_funs += stats.covered_funs;
        self.total_branches += stats.total_branches;
        self.covered_branches += stats.covered_branches;
    }
}

#[derive(Debug, clap::ValueEnum, Clone, Copy)]
pub enum HtmlResources {
    Bundled,
    Cdn,
}

#[derive(Clone, Debug)]
pub struct Config {
    hi_limit: f64,
    med_limit: f64,
    fn_hi_limit: f64,
    fn_med_limit: f64,
    branch_hi_limit: f64,
    branch_med_limit: f64,
    date: Option<DateTime<Utc>>,
    branch_enabled: bool,
    precision: usize,
    html_resources: HtmlResources,
}

impl Config {
    fn new(
        cfg: &ConfigFile,
        branch_enabled: bool,
        precision: usize,
        no_date: bool,
        html_resources: HtmlResources,
    ) -> Config {
        Config {
            hi_limit: cfg.hi_limit.unwrap_or(90.),
            med_limit: cfg.med_limit.unwrap_or(75.),
            fn_hi_limit: cfg.fn_hi_limit.unwrap_or(90.),
            fn_med_limit: cfg.fn_med_limit.unwrap_or(75.),
            branch_hi_limit: cfg.branch_hi_limit.unwrap_or(90.),
            branch_med_limit: cfg.branch_med_limit.unwrap_or(75.),
            date: if no_date { None } else { Some(Utc::now()) },
            branch_enabled,
            precision,
            html_resources,
        }
    }
}

#[derive(Deserialize, Debug, Default)]
pub struct ConfigFile {
    hi_limit: Option<f64>,
    med_limit: Option<f64>,
    fn_hi_limit: Option<f64>,
    fn_med_limit: Option<f64>,
    branch_hi_limit: Option<f64>,
    branch_med_limit: Option<f64>,
    templates: Option<HashMap<String, String>>,
}

impl ConfigFile {
    fn load(config: Option<&Path>) -> ConfigFile {
        if let Some(path) = config {
            let file = File::open(path).unwrap();
            let reader = BufReader::new(file);
            serde_json::from_reader(reader).unwrap()
        } else {
            Default::default()
        }
    }
}

static BULMA_CDN_VERSION: &str = "0.9.1";
static BULMA_BUNDLED: &[u8] = include_bytes!("bulma/bulma-0.9.1.min.css");

fn load_template(path: &str) -> String {
    fs::read_to_string(path).unwrap()
}
fn get_templates(user_templates: &Option<HashMap<String, String>>) -> HashMap<String, String> {
    let mut result: HashMap<String, String> = HashMap::from([
        ("components.html", include_str!("templates/components.html")),
        ("base.html", include_str!("templates/base.html")),
        ("index.html", include_str!("templates/index.html")),
        ("file.html", include_str!("templates/file.html")),
        (
            BadgeStyle::Flat.template_name(),
            include_str!("templates/badges/flat.svg"),
        ),
        (
            BadgeStyle::FlatSquare.template_name(),
            include_str!("templates/badges/flat_square.svg"),
        ),
        (
            BadgeStyle::ForTheBadge.template_name(),
            include_str!("templates/badges/for_the_badge.svg"),
        ),
        (
            BadgeStyle::Plastic.template_name(),
            include_str!("templates/badges/plastic.svg"),
        ),
        (
            BadgeStyle::Social.template_name(),
            include_str!("templates/badges/social.svg"),
        ),
    ])
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();

    if let Some(user_templates) = user_templates {
        let user_templates: HashMap<String, String> = user_templates
            .iter()
            .map(|(k, v)| (k.to_owned(), load_template(v)))
            .collect();
        result.extend(user_templates);
    }
    result
}

pub fn get_config(
    output_config_file: Option<&Path>,
    branch_enabled: bool,
    precision: usize,
    no_date: bool,
    html_resources: HtmlResources,
) -> (Tera, Config) {
    let user_conf = ConfigFile::load(output_config_file);
    let conf = Config::new(
        &user_conf,
        branch_enabled,
        precision,
        no_date,
        html_resources,
    );

    let mut tera = Tera::default();

    tera.register_filter("severity", conf.clone());
    tera.register_function("percent", percent);

    tera.add_raw_templates(get_templates(&user_conf.templates))
        .unwrap();

    (tera, conf)
}

impl tera::Filter<f64, tera::TeraResult<&'static str>> for Config {
    fn call(&self, rate: f64, kwargs: Kwargs, _: &State<'_>) -> tera::TeraResult<&'static str> {
        let kind = kwargs.get::<&str>("kind")?.unwrap_or("lines");

        fn severity(hi: f64, medium: f64, rate: f64) -> &'static str {
            if hi <= rate && rate <= 100. {
                "success"
            } else if medium <= rate && rate < hi {
                "warning"
            } else {
                "danger"
            }
        }

        match kind {
            "lines" => Ok(severity(self.hi_limit, self.med_limit, rate)),
            "branches" => Ok(severity(self.branch_hi_limit, self.branch_med_limit, rate)),
            "functions" => Ok(severity(self.fn_hi_limit, self.fn_med_limit, rate)),
            _ => Err(tera::Error::message("Unsupported kind")),
        }
    }
}

fn create_parent(path: &Path) {
    let dest_parent = path.parent().unwrap();
    if !dest_parent.exists() && fs::create_dir_all(dest_parent).is_err() {
        panic!("Cannot create parent directory: {:?}", dest_parent);
    }
}

fn add_html_ext(path: &Path) -> PathBuf {
    if let Some(ext) = path.extension() {
        let mut ext = ext.to_str().unwrap().to_owned();
        ext.push_str(".html");
        path.with_extension(ext)
    } else {
        path.with_extension(".html")
    }
}

fn get_stats(result: &CovResult) -> HtmlStats {
    let total_lines = result.lines.len();
    let covered_lines = result.lines.values().filter(|x| **x > 0).count();
    let total_funs = result.functions.len();
    let covered_funs = result.functions.values().filter(|f| f.executed).count();
    let total_branches = result.branches.values().map(|v| v.len()).sum();
    let covered_branches = result
        .branches
        .values()
        .map(|v| v.iter().filter(|x| **x).count())
        .sum();

    HtmlStats {
        total_lines,
        covered_lines,
        total_funs,
        covered_funs,
        total_branches,
        covered_branches,
    }
}

#[inline(always)]
fn get_percentage_of_covered_lines(covered_lines: usize, total_lines: usize) -> f64 {
    if total_lines != 0 {
        covered_lines as f64 / total_lines as f64 * 100.0
    } else {
        // If the file is empty (no lines) then the coverage
        // must be 100% (0% means "bad" which is not the case).
        100.0
    }
}

fn percent(kwargs: Kwargs, _: &State<'_>) -> tera::TeraResult<f64> {
    let num = kwargs.must_get::<usize>("num")?;
    let den = kwargs.must_get::<usize>("den")?;
    Ok(get_percentage_of_covered_lines(num, den))
}

fn get_base(rel_path: &Path) -> String {
    let count = rel_path.components().count() - 1 /* -1 for the file itself */;
    if count == 0 {
        // An empty base would turn `{base}/bulma.min.css` into an absolute `/bulma.min.css`.
        return "./".to_string();
    }
    "../".repeat(count)
}

fn get_dirs_result(global: Arc<Mutex<HtmlGlobalStats>>, rel_path: &Path, stats: &HtmlStats) {
    let parent = rel_path.parent().unwrap().to_str().unwrap().to_string();
    let file_name = rel_path.file_name().unwrap().to_str().unwrap().to_string();
    let mut global = global.lock().unwrap();
    let fs = HtmlFileStats {
        stats: stats.clone(),
        abs_prefix: global
            .abs_prefix
            .as_ref()
            .map(|p| Path::new(p).join(&parent)),
    };
    global.stats.add(stats);
    let p = global.abs_prefix.clone();
    let entry = global.dirs.entry(parent);
    match entry {
        btree_map::Entry::Occupied(ds) => {
            let ds = ds.into_mut();
            ds.stats.add(stats);
            ds.files.insert(file_name, fs);
        }
        btree_map::Entry::Vacant(v) => {
            let mut files = BTreeMap::new();
            files.insert(file_name, fs);
            v.insert(HtmlDirStats {
                files,
                stats: stats.clone(),
                abs_prefix: p,
            });
        }
    };
}

fn make_context(conf: &Config, path_to_root: &str) -> Context {
    let mut ctx = Context::new();

    let overridden_bulma = std::env::var("BULMA_VERSION").ok();
    let bulma_url = match conf.html_resources {
        HtmlResources::Bundled => {
            if overridden_bulma.is_some() {
                warn!("BULMA_VERSION env var is incompatible with --html-resources=bundled");
            }
            format!("{}/bulma.min.css", path_to_root.trim_end_matches('/'))
        }
        HtmlResources::Cdn => {
            let version = overridden_bulma.as_deref().unwrap_or(BULMA_CDN_VERSION);
            format!("https://cdn.jsdelivr.net/npm/bulma@{version}/css/bulma.min.css")
        }
    };
    ctx.insert("bulma_url", &bulma_url);

    ctx.insert(
        "date",
        &conf.date.map(|d| d.format("%Y-%m-%d %H:%M").to_string()),
    );
    ctx.insert("precision", &conf.precision);
    ctx.insert("branch_enabled", &conf.branch_enabled);

    ctx
}

pub fn gen_index(tera: &Tera, global: &HtmlGlobalStats, conf: &Config, output: &Path) {
    let output_file = output.join("index.html");
    create_parent(&output_file);
    let mut output_stream = match File::create(&output_file) {
        Err(_) => {
            eprintln!("Cannot create file {output_file:?}");
            return;
        }
        Ok(f) => f,
    };

    let mut ctx = make_context(conf, ".");
    let empty: &[&str] = &[];
    ctx.insert("current", "top_level");
    ctx.insert("parents", empty);
    ctx.insert("stats", &global.stats);
    ctx.insert("items", &global.dirs);
    ctx.insert("kind", "Directory");

    let out = tera.render("index.html", &ctx).unwrap();

    if output_stream.write_all(out.as_bytes()).is_err() {
        eprintln!("Cannot write the file {output_file:?}");
        return;
    }

    for (dir_name, dir_stats) in global.dirs.iter() {
        gen_dir_index(tera, dir_name, dir_stats, conf, output);
    }
}

pub fn gen_dir_index(
    tera: &Tera,
    dir_name: &str,
    dir_stats: &HtmlDirStats,
    conf: &Config,
    output: &Path,
) {
    let index = Path::new(dir_name).join("index.html");
    let layers = index.components().count() - 1;
    let prefix = "../".repeat(layers) + "index.html";
    let output_file = output.join(&index);
    create_parent(&output_file);
    let mut output = match File::create(&output_file) {
        Err(_) => {
            eprintln!("Cannot create file {output_file:?}");
            return;
        }
        Ok(f) => f,
    };

    let mut ctx = make_context(conf, &get_base(&index));
    ctx.insert("current", dir_name);
    let parent_link = match &dir_stats.abs_prefix {
        Some(p) => p.join(PathBuf::from("index.html")),
        None => prefix.into(),
    };
    ctx.insert("parents", &[(parent_link, "top_level")]);
    ctx.insert("stats", &dir_stats.stats);
    ctx.insert("items", &dir_stats.files);
    ctx.insert("kind", "File");

    let out = tera.render("index.html", &ctx).unwrap();

    if output.write_all(out.as_bytes()).is_err() {
        eprintln!("Cannot write the file {output_file:?}");
    }
}

fn gen_html(
    tera: &Tera,
    path: &Path,
    result: &CovResult,
    conf: &Config,
    output: &Path,
    rel_path: &Path,
    global: Arc<Mutex<HtmlGlobalStats>>,
    abs_link_prefix: &Option<String>,
) {
    if !rel_path.is_relative() {
        return;
    }

    let mut f = match File::open(path) {
        Err(_) => {
            //eprintln!("Warning: cannot open file {:?}", path);
            return;
        }
        Ok(f) => f,
    };

    let stats = get_stats(result);
    get_dirs_result(global, rel_path, &stats);

    let output_file = output.join(add_html_ext(rel_path));
    create_parent(&output_file);
    let mut output = match File::create(&output_file) {
        Err(_) => {
            eprintln!("Cannot create file {output_file:?}");
            return;
        }
        Ok(f) => f,
    };
    let base_url = get_base(rel_path);
    let filename = rel_path.file_name().unwrap().to_str().unwrap();
    let parent = rel_path.parent().unwrap().to_str().unwrap().to_string();
    let mut index_url = base_url;
    index_url.push_str("index.html");

    let mut ctx = make_context(conf, &get_base(rel_path));
    ctx.insert("current", filename);

    let (top_level_link, parent_link) = match abs_link_prefix {
        Some(prefix) => {
            let prefix_buf = PathBuf::from(prefix);
            let mut top_level = prefix_buf.clone();
            top_level.push("index.html");
            let parent_buf = PathBuf::from(parent.clone());
            let mut abs_parent = prefix_buf.join(parent_buf);
            abs_parent.push(PathBuf::from("index.html"));
            (
                top_level.display().to_string(),
                abs_parent.display().to_string(),
            )
        }
        None => (index_url.to_string(), "./index.html".to_string()),
    };
    ctx.insert(
        "parents",
        &[
            (top_level_link, "top_level"),
            (parent_link, parent.as_str()),
        ],
    );
    ctx.insert("stats", &stats);

    let mut file_buf = Vec::new();
    if let Err(e) = f.read_to_end(&mut file_buf) {
        eprintln!("Failed to read {}: {}", path.display(), e);
        return;
    }

    let file_utf8 = String::from_utf8_lossy(&file_buf);
    if matches!(&file_utf8, Cow::Owned(_)) {
        // from_utf8_lossy needs to reallocate only when invalid UTF-8, warn.
        eprintln!(
            "Warning: invalid utf-8 characters in source file {}. They will be replaced by U+FFFD",
            path.display()
        );
    }

    let items = file_utf8
        .lines()
        .enumerate()
        .map(move |(i, l)| {
            let index = i + 1;
            let count = result
                .lines
                .get(&(index as u32))
                .map(|&v| v as i64)
                .unwrap_or(-1);

            (index, count, l)
        })
        .collect::<Vec<_>>();

    ctx.insert("items", &items);

    let out = tera.render("file.html", &ctx).unwrap();

    if output.write_all(out.as_bytes()).is_err() {
        eprintln!("Cannot write the file {output_file:?}");
    }
}

pub fn consumer_html(
    tera: &Tera,
    receiver: HtmlJobReceiver,
    global: Arc<Mutex<HtmlGlobalStats>>,
    output: &Path,
    conf: Config,
    abs_link_prefix: &Option<String>,
) {
    while let Ok(job) = receiver.recv() {
        if job.is_none() {
            break;
        }
        let job = job.unwrap();
        gen_html(
            tera,
            &job.abs_path,
            &job.result,
            &conf,
            output,
            &job.rel_path,
            global.clone(),
            abs_link_prefix,
        );
    }
}

/// Different available styles to render badges with [`gen_badge`].
#[derive(Clone, Copy)]
pub enum BadgeStyle {
    Flat,
    FlatSquare,
    ForTheBadge,
    Plastic,
    Social,
}

impl BadgeStyle {
    /// Name of the template as registered with Tera.
    fn template_name(self) -> &'static str {
        match self {
            Self::Flat => "badge_flat.svg",
            Self::FlatSquare => "badge_flat_square.svg",
            Self::ForTheBadge => "badge_for_the_badge.svg",
            Self::Plastic => "badge_plastic.svg",
            Self::Social => "badge_social.svg",
        }
    }

    /// Output path where the generator writes the file to.
    fn path(self) -> &'static Path {
        Path::new(match self {
            Self::Flat => "badges/flat.svg",
            Self::FlatSquare => "badges/flat_square.svg",
            Self::ForTheBadge => "badges/for_the_badge.svg",
            Self::Plastic => "badges/plastic.svg",
            Self::Social => "badges/social.svg",
        })
    }

    /// Create an iterator over all possible values of this enum.
    pub fn iter() -> impl Iterator<Item = Self> {
        [
            Self::Flat,
            Self::FlatSquare,
            Self::ForTheBadge,
            Self::Plastic,
            Self::Social,
        ]
        .iter()
        .copied()
    }
}

/// Generate coverage badges, typically for use in a README.md if the HTML output is hosted on a
/// website like GitHub Pages.
pub fn gen_badge(tera: &Tera, stats: &HtmlStats, conf: &Config, output: &Path, style: BadgeStyle) {
    let output_file = output.join(style.path());
    create_parent(&output_file);
    let mut output_stream = match File::create(&output_file) {
        Err(_) => {
            eprintln!("Cannot create file {output_file:?}");
            return;
        }
        Ok(f) => f,
    };

    let mut ctx = make_context(conf, ".");
    ctx.insert(
        "current",
        &(get_percentage_of_covered_lines(stats.covered_lines, stats.total_lines) as usize),
    );
    ctx.insert("hi_limit", &conf.hi_limit);
    ctx.insert("med_limit", &conf.med_limit);

    let out = tera.render(style.template_name(), &ctx).unwrap();

    if output_stream.write_all(out.as_bytes()).is_err() {
        eprintln!("Cannot write the file {output_file:?}");
    }
}

/// Generate a coverage.json file that can be used with shields.io/endpoint to dynamically create
/// badges from the contained information.
///
/// For example, when hosting the coverage output on GitHub Pages, the file would be available at
/// `https://<username>.github.io/<project>/coverage.json` and could be used with shields.io by
/// using the following URL to generate a covergage badge:
///
/// ```text
/// https://shields.io/endpoint?url=https://<username>.github.io/<project>/coverage.json
/// ```
///
/// `<username>` and `<project>` should be replaced with a real username and project name
/// respectively, for the URL to work.
pub fn gen_coverage_json(stats: &HtmlStats, conf: &Config, output: &Path, precision: usize) {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct CoverageData {
        schema_version: u32,
        label: &'static str,
        message: String,
        color: &'static str,
    }

    let output_file = output.join("coverage.json");
    create_parent(&output_file);
    let mut output_stream = match File::create(&output_file) {
        Err(_) => {
            eprintln!("Cannot create file {output_file:?}");
            return;
        }
        Ok(f) => f,
    };

    let coverage = get_percentage_of_covered_lines(stats.covered_lines, stats.total_lines);

    let res = serde_json::to_writer(
        &mut output_stream,
        &CoverageData {
            schema_version: 1,
            label: "coverage",
            message: format!("{coverage:.precision$}%"),
            color: if coverage >= conf.hi_limit {
                "green"
            } else if coverage >= conf.med_limit {
                "yellow"
            } else {
                "red"
            },
        },
    );

    if res.is_err() {
        eprintln!("cannot write the file {output_file:?}");
    }
}

pub fn gen_bundled_resources(conf: &Config, output: &Path) {
    if !matches!(conf.html_resources, HtmlResources::Bundled) {
        return;
    }

    let bulma = output.join("bulma.min.css");
    if let Err(err) = std::fs::write(&bulma, BULMA_BUNDLED) {
        eprintln!("cannot write {}: {err:?}", bulma.display());
    }
}

#[cfg(test)]
mod tests {
    use super::{gen_index, get_base, get_config, get_percentage_of_covered_lines, HtmlResources};
    use crate::defs::{HtmlDirStats, HtmlFileStats, HtmlGlobalStats, HtmlStats};
    use std::collections::BTreeMap;
    use std::path::Path;

    #[test]
    fn test_get_percentage_of_covered_lines() {
        assert_eq!(get_percentage_of_covered_lines(5, 5), 100.0);
        assert_eq!(get_percentage_of_covered_lines(1, 2), 50.0);
        assert_eq!(get_percentage_of_covered_lines(200, 500), 40.0);
        assert_eq!(get_percentage_of_covered_lines(0, 0), 100.0);
        assert_eq!(get_percentage_of_covered_lines(5, 0), 100.0);
    }

    #[test]
    fn test_get_base() {
        // A file at the top level must still link relatively, not to the filesystem root.
        assert_eq!(get_base(Path::new("build.rs")), "./");
        assert_eq!(get_base(Path::new("src/lib.rs")), "../");
        assert_eq!(get_base(Path::new("a/b/c.rs")), "../../");
    }

    #[test]
    fn test_root_index_uses_relative_stylesheet_link() {
        // A top-level file is grouped under the "" directory, whose index overwrites the root one.
        let mut files = BTreeMap::new();
        files.insert(
            "build.rs".to_string(),
            HtmlFileStats {
                stats: HtmlStats::default(),
                abs_prefix: None,
            },
        );
        let mut global = HtmlGlobalStats::default();
        global.dirs.insert(
            String::new(),
            HtmlDirStats {
                files,
                stats: HtmlStats::default(),
                abs_prefix: None,
            },
        );

        let (tera, conf) = get_config(None, false, 2, true, HtmlResources::Bundled);
        let output = tempfile::tempdir().unwrap();
        gen_index(&tera, &global, &conf, output.path());

        let index = std::fs::read_to_string(output.path().join("index.html")).unwrap();
        assert!(index.contains("\"./bulma.min.css\""), "{}", index);
    }
}
