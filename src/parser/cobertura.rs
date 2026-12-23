use super::xml::{attribute, line_number, record_line, CoverageReader};
use super::{get_xml_attribute, CovResult, Function, ParserError};
use log::warn;
use quick_xml::events::Event;
use quick_xml::XmlVersion;
use std::io::BufRead;
use std::path::Path;

mod branches;
mod sources;
use branches::BranchLine;
use sources::source_path;

/// Parse Cobertura coverage, resolving filenames relative to its source roots.
pub fn parse_cobertura_xml_report(
    reader: impl BufRead,
    source_dir: Option<&Path>,
    branch_enabled: bool,
) -> Result<Vec<(String, CovResult)>, ParserError> {
    let mut reader = CoverageReader::new(reader);
    let mut results = Vec::new();
    let mut sources = Vec::new();
    let mut source = None;
    let mut file: Option<(String, CovResult)> = None;
    let mut class_name = String::new();
    let mut method: Option<(String, Function)> = None;
    let mut branch: Option<BranchLine> = None;
    let mut aggregate_branches = false;
    loop {
        match reader.read_event()? {
            Event::Start(e) => match e.local_name().into_inner() {
                "source" => source = Some(String::new()),
                "class" => {
                    let filename = get_xml_attribute(&e, "filename")?;
                    if filename.is_empty() || file.is_some() {
                        return Err(ParserError::InvalidRecord(
                            "Invalid Cobertura class filename".into(),
                        ));
                    }
                    class_name = get_xml_attribute(&e, "name")?;
                    file = Some((filename, CovResult::default()));
                }
                "method" if file.is_some() => {
                    let name = get_xml_attribute(&e, "name")?;
                    let signature = attribute(&e, "signature")?.unwrap_or_default();
                    method = Some((
                        format!("{class_name}::{name}{signature}"),
                        Function {
                            start: 0,
                            executed: false,
                        },
                    ));
                }
                "line" if file.is_some() => {
                    let number = line_number(&e, "number")?;
                    let hits = get_xml_attribute(&e, "hits")?.parse::<u64>()?;
                    if let Some((_, function)) = method.as_mut() {
                        if function.start == 0 || number < function.start {
                            function.start = number;
                        }
                        function.executed |= hits > 0;
                    } else {
                        record_line(&mut file.as_mut().unwrap().1, number, hits);
                        if branch_enabled && attribute(&e, "branch")?.as_deref() == Some("true") {
                            branch = Some(BranchLine::new(&e, number)?);
                        }
                    }
                }
                "condition" if branch.is_some() => {
                    branch.as_mut().unwrap().condition(&e)?;
                }
                _ => {}
            },
            Event::Text(e) if source.is_some() => {
                source
                    .as_mut()
                    .unwrap()
                    .push_str(&e.xml_content(XmlVersion::Implicit1_0));
            }
            Event::CData(e) if source.is_some() => {
                source
                    .as_mut()
                    .unwrap()
                    .push_str(&e.xml_content(XmlVersion::Implicit1_0));
            }
            Event::GeneralRef(e) if source.is_some() => {
                let source = source.as_mut().unwrap();
                if let Some(character) = e.resolve_char_ref()? {
                    source.push(character);
                } else {
                    source.push_str(quick_xml::escape::resolve_xml_entity(&e).ok_or_else(
                        || ParserError::InvalidRecord(format!("Unknown XML entity: {e:?}")),
                    )?);
                }
            }
            Event::End(e) => match e.local_name().into_inner() {
                "source" => {
                    if let Some(source) = source.take() {
                        sources.push(source.trim().to_owned());
                    }
                }
                "line" => {
                    if let Some(branch) = branch.take() {
                        let number = branch.number;
                        let (coverage, aggregate) = branch.coverage()?;
                        aggregate_branches |= aggregate;
                        file.as_mut().unwrap().1.branches.insert(number, coverage);
                    }
                }
                "method" => {
                    if let Some((name, function)) = method.take() {
                        if function.start != 0 {
                            file.as_mut().unwrap().1.functions.insert(name, function);
                        }
                    }
                }
                "class" => {
                    if let Some(file) = file.take() {
                        results.push(file);
                    }
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    if aggregate_branches {
        warn!("Cobertura contains branch totals without individual branch identities; coverage cannot be merged accurately across overlapping reports. Merge native coverage data before exporting Cobertura.");
    }
    for (filename, _) in &mut results {
        *filename = source_path(filename, &sources, source_dir)?;
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(lines: &str) -> String {
        format!(
            r#"<coverage line-rate="0.5"><packages><package name="p"><classes><class name="Example" filename="src/Example.py"><methods/><lines>{lines}</lines></class></classes></package></packages></coverage>"#
        )
    }

    #[test]
    fn cobertura_preserves_class_lines_methods_and_source_roots() {
        let xml = r#"<?xml version="1.0"?><coverage line-rate="0.5">
          <sources><source>project&amp;a&#47;<![CDATA[src]]></source></sources><packages><package name="p"><classes>
          <class name="Example" filename="Example.py"><methods><method name="answer" signature="(bool)"><lines>
            <line number="2" hits="4"/><line number="3" hits="0"/>
          </lines></method></methods><lines>
            <line number="2" hits="4" branch="true" condition-coverage="50% (1/2)"><conditions><condition number="0" type="jump" coverage="50%"/></conditions></line>
            <line number="3" hits="0"/>
          </lines></class></classes></package></packages></coverage>"#;
        let results = parse_cobertura_xml_report(xml.as_bytes(), None, true).unwrap();
        assert_eq!(results.len(), 1);
        let (name, coverage) = &results[0];
        assert_eq!(name, "project&a/src/Example.py");
        assert_eq!(coverage.lines, [(2, 4), (3, 0)].iter().cloned().collect());
        assert_eq!(
            coverage.branches,
            [(2, vec![true, false])].iter().cloned().collect()
        );
        assert_eq!(
            coverage.functions["Example::answer(bool)"],
            Function {
                start: 2,
                executed: true
            }
        );
        assert!(
            parse_cobertura_xml_report(xml.as_bytes(), None, false).unwrap()[0]
                .1
                .branches
                .is_empty()
        );
    }

    #[test]
    fn cobertura_merges_explicit_branch_identities_across_reports() {
        let xml = report(
            r#"<line number="2" hits="1" branch="true" condition-coverage="50% (1/2)"><conditions>
          <condition number="1" type="jump" coverage="100%"/>
          <condition number="0" type="jump" coverage="0%"/>
        </conditions></line>"#,
        );
        let mut results = parse_cobertura_xml_report(xml.as_bytes(), None, true).unwrap();
        assert_eq!(results[0].1.branches[&2], vec![false, true]);
        // grcov writes individual conditions as 0 or 1.
        let complementary = report(
            r#"<line number="2" hits="1" branch="true" condition-coverage="50% (1/2)"><conditions>
          <condition number="0" type="jump" coverage="1"/>
          <condition number="1" type="jump" coverage="0"/>
        </conditions></line>"#,
        );
        let other = parse_cobertura_xml_report(complementary.as_bytes(), None, true)
            .unwrap()
            .remove(0)
            .1;
        crate::merge_results(&mut results[0].1, other);
        assert_eq!(results[0].1.branches[&2], vec![true, true]);
    }

    #[test]
    fn cobertura_resolves_multiple_source_roots_without_guessing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("a")).unwrap();
        std::fs::create_dir(dir.path().join("b")).unwrap();
        std::fs::write(dir.path().join("b/file.py"), "pass").unwrap();
        let xml = report("<line number=\"1\" hits=\"1\"/>")
            .replace("src/Example.py", "file.py")
            .replace(
                "<packages>",
                "<sources><source>a</source><source>b</source><source>./b</source></sources><packages>",
            );
        assert_eq!(
            parse_cobertura_xml_report(xml.as_bytes(), Some(dir.path()), false).unwrap()[0].0,
            "b/file.py"
        );
        std::fs::write(dir.path().join("a/file.py"), "pass").unwrap();
        assert!(parse_cobertura_xml_report(xml.as_bytes(), Some(dir.path()), false).is_err());
    }

    #[test]
    fn cobertura_rejects_invalid_line_and_branch_counts() {
        for line in [
            r#"<line number="0" hits="1"/>"#,
            r#"<line number="1"/>"#,
            r#"<line number="1" hits="-1"/>"#,
            r#"<line number="1" hits="1" branch="true" condition-coverage="150% (3/2)"/>"#,
            r#"<line number="1" hits="1" branch="true" condition-coverage="50%"/>"#,
            r#"<line number="1" hits="1" branch="true" condition-coverage="100% (1/1)"><conditions><condition number="0" coverage="0%"/></conditions></line>"#,
            r#"<line number="1" hits="1" branch="true" condition-coverage="100% (2/2)"><conditions><condition number="0" coverage="100%"/><condition number="0" coverage="100%"/></conditions></line>"#,
            r#"<line number="1" hits="1" branch="true" condition-coverage="50% (1/2)"><conditions><condition number="0" coverage="100%"/><condition number="2" coverage="0%"/></conditions></line>"#,
            r#"<line number="1" hits="1" branch="true" condition-coverage="100% (1/1)"><conditions><condition number="0" coverage="2"/></conditions></line>"#,
        ] {
            assert!(
                parse_cobertura_xml_report(report(line).as_bytes(), None, true).is_err(),
                "{}",
                line
            );
        }
        assert!(parse_cobertura_xml_report(&b"<coverage><packages>"[..], None, true).is_err());
    }
}
