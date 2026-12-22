use crate::{normalize_path, CovResult};
use regex::Regex;
use rustc_hash::FxHashMap;
use std::path::{Path, PathBuf};

pub enum FilterType {
    Line(u32),
    Branch(u32),
    Both(u32),
}

type LineRanges = FxHashMap<PathBuf, Vec<(u32, u32)>>;

#[derive(Default)]
pub struct FileFilter {
    excl_line: Option<Regex>,
    excl_start: Option<Regex>,
    excl_stop: Option<Regex>,
    excl_br_line: Option<Regex>,
    excl_br_start: Option<Regex>,
    excl_br_stop: Option<Regex>,
    incl_explicit: Option<LineRanges>,
}

impl FileFilter {
    pub fn new(
        excl_line: Option<Regex>,
        excl_start: Option<Regex>,
        excl_stop: Option<Regex>,
        excl_br_line: Option<Regex>,
        excl_br_start: Option<Regex>,
        excl_br_stop: Option<Regex>,
        incl_explicit: Option<PathBuf>,
    ) -> Self {
        Self {
            excl_line,
            excl_start,
            excl_stop,
            excl_br_line,
            excl_br_start,
            excl_br_stop,
            incl_explicit: incl_explicit.map(|path| {
                let file = std::fs::File::open(path).unwrap();
                let entries: LineRanges =
                    serde_json::from_reader(std::io::BufReader::new(file)).unwrap();
                entries
                    .into_iter()
                    .filter_map(|(path, ranges)| Some((normalize_path(path, true)?, ranges)))
                    .collect()
            }),
        }
    }

    pub(crate) fn apply(&self, file: &Path, name: &Path, result: &mut CovResult) -> Option<()> {
        if let Some(entries) = &self.incl_explicit {
            let ranges = entries.get(name).or_else(|| entries.get(file))?;
            let included = |line: &u32| {
                ranges
                    .iter()
                    .any(|(start, end)| start <= line && line <= end)
            };
            result.lines.retain(|line, _| included(line));
            result.branches.retain(|line, _| included(line));
        }

        for exclusion in self.create(file) {
            if let FilterType::Line(n) | FilterType::Both(n) = exclusion {
                result.lines.remove(&n);
            }
            if let FilterType::Branch(n) | FilterType::Both(n) = exclusion {
                result.branches.remove(&n);
            }
        }
        Some(())
    }

    pub fn create(&self, file: &Path) -> Vec<FilterType> {
        if self.excl_line.is_none()
            && self.excl_start.is_none()
            && self.excl_br_line.is_none()
            && self.excl_br_start.is_none()
        {
            return Vec::new();
        }

        let file = std::fs::read_to_string(file);
        let file = if let Ok(file) = file {
            file
        } else {
            return Vec::new();
        };

        let mut ignore_br = false;
        let mut ignore = false;

        file.split('\n')
            .enumerate()
            .filter_map(move |(number, line)| {
                // Line numbers are 1-based.
                let number = (number + 1) as u32;

                // The file is split on \n, which may result in a trailing \r
                // on Windows. Remove it.
                let line = line.strip_suffix('\r').unwrap_or(line);

                // End a branch ignore region. Region endings are exclusive.
                if ignore_br && self.excl_br_stop.as_ref().is_some_and(|f| f.is_match(line)) {
                    ignore_br = false
                }

                // End a line ignore region. Region endings are exclusive.
                if ignore && self.excl_stop.as_ref().is_some_and(|f| f.is_match(line)) {
                    ignore = false
                }

                // Start a branch ignore region. Region starts are inclusive.
                if !ignore_br
                    && self
                        .excl_br_start
                        .as_ref()
                        .is_some_and(|f| f.is_match(line))
                {
                    ignore_br = true;
                }

                // Start a line ignore region. Region starts are inclusive.
                if !ignore && self.excl_start.as_ref().is_some_and(|f| f.is_match(line)) {
                    ignore = true;
                }

                // Region decisions take precedence over single-line rules.
                let flags = if ignore || ignore_br {
                    (ignore, ignore_br)
                } else {
                    (
                        self.excl_line.as_ref().is_some_and(|f| f.is_match(line)),
                        self.excl_br_line.as_ref().is_some_and(|f| f.is_match(line)),
                    )
                };
                match flags {
                    (true, true) => Some(FilterType::Both(number)),
                    (true, false) => Some(FilterType::Line(number)),
                    (false, true) => Some(FilterType::Branch(number)),
                    (false, false) => None,
                }
            })
            .collect()
    }
}
