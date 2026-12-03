use super::ParserError;
use std::collections::BTreeSet;
use std::path::Path;

pub(super) fn source_path(
    filename: &str,
    sources: &[String],
    source_dir: Option<&Path>,
) -> Result<String, ParserError> {
    let filename = filename.replace('\\', "/");
    if Path::new(&filename).is_absolute()
        || filename.as_bytes().get(1) == Some(&b':')
        || sources.is_empty()
    {
        return Ok(filename);
    }
    let mut candidates: BTreeSet<_> = sources
        .iter()
        .map(|source| {
            let path = Path::new(&source.replace('\\', "/")).join(&filename);
            crate::normalize_path(&path, false).unwrap_or(path)
        })
        .collect();
    if candidates.len() > 1 {
        candidates.retain(|path| {
            source_dir
                .unwrap_or_else(|| Path::new("."))
                .join(path)
                .is_file()
        });
    }
    if candidates.len() != 1 {
        return Err(ParserError::InvalidData(format!("Cannot resolve Cobertura filename '{filename}' against multiple source roots; provide the source files with --source-dir")));
    }
    Ok(candidates
        .into_iter()
        .next()
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/"))
}
