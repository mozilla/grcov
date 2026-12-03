use super::xml::{attribute, line_number, record_line, CoverageReader};
use super::{get_xml_attribute, CovResult, Function, ParserError};
use log::warn;
use quick_xml::events::{BytesStart, Event};
use std::io::BufRead;

/// Parse application coverage from Clover and OpenClover XML reports.
pub fn parse_clover_xml_report(
    reader: impl BufRead,
    branch_enabled: bool,
) -> Result<Vec<(String, CovResult)>, ParserError> {
    let mut reader = CoverageReader::new(reader);
    let mut results = Vec::new();
    let mut project = false;
    let mut file: Option<(String, CovResult)> = None;
    let mut branch_metrics = false;
    let mut missing_branch_details = false;
    loop {
        match reader.read_event()? {
            Event::Start(e) => match e.local_name().into_inner() {
                "project" => project = true,
                "file" if project => {
                    let path = match attribute(&e, "path")? {
                        Some(path) => path,
                        None => get_xml_attribute(&e, "name")?,
                    };
                    if path.is_empty() || file.is_some() {
                        return Err(ParserError::InvalidRecord("Invalid Clover file".into()));
                    }
                    file = Some((path.replace('\\', "/"), CovResult::default()));
                    branch_metrics = false;
                }
                "metrics" if file.is_some() && branch_enabled => {
                    if let Some(count) = attribute(&e, "conditionals")? {
                        branch_metrics |= count.parse::<u64>()? > 0;
                    }
                }
                "line" if project => {
                    let (_, result) = file.as_mut().ok_or_else(|| {
                        ParserError::InvalidRecord("Clover line outside file".into())
                    })?;
                    parse_line(&e, result, branch_enabled)?;
                }
                _ => {}
            },
            Event::End(e) => match e.local_name().into_inner() {
                "project" => project = false,
                "file" if project => {
                    if let Some(file) = file.take() {
                        missing_branch_details |= branch_metrics && file.1.branches.is_empty();
                        results.push(file);
                    }
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    if missing_branch_details {
        warn!("Clover has aggregate branch metrics without per-line condition records; those branch metrics cannot be imported.");
    }
    Ok(results)
}

fn parse_line(
    event: &BytesStart<'_>,
    result: &mut CovResult,
    branch_enabled: bool,
) -> Result<(), ParserError> {
    let line = line_number(event, "num")?;
    let kind = get_xml_attribute(event, "type")?;
    let hits = match kind.as_str() {
        "cond" => {
            let taken = get_xml_attribute(event, "truecount")?.parse::<u64>()?;
            let not_taken = get_xml_attribute(event, "falsecount")?.parse::<u64>()?;
            if branch_enabled {
                result
                    .branches
                    .entry(line)
                    .or_default()
                    .extend([taken > 0, not_taken > 0]);
            }
            taken
                .checked_add(not_taken)
                .ok_or_else(|| ParserError::InvalidData("Clover execution count overflow".into()))?
        }
        "stmt" | "method" => get_xml_attribute(event, "count")?.parse()?,
        _ => {
            return Err(ParserError::InvalidRecord(format!(
                "Unknown Clover line type: {kind}"
            )))
        }
    };
    record_line(result, line, hits);
    if kind == "method" {
        if let Some(name) = attribute(event, "signature")?.or(attribute(event, "name")?) {
            result.functions.insert(
                format!("{name}@{line}"),
                Function {
                    start: line,
                    executed: hits > 0,
                },
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clover_preserves_lines_conditions_and_methods_without_test_sources() {
        let xml = r#"<coverage clover="5.1.1"><project><package name="example">
          <file name="Example.java" path="src/a&amp;b/Example.java">
            <line num="3" type="method" signature="answer(boolean)" count="4"/>
            <line num="3" type="stmt" count="4"/>
            <line num="3" type="cond" truecount="2" falsecount="0"/>
            <line num="3" type="cond" truecount="0" falsecount="1"/>
            <line num="4" type="stmt" count="0"/>
          </file></package></project>
          <testproject><file name="ExampleTest.java"><line num="1" type="stmt" count="1"/></file></testproject>
        </coverage>"#;
        let results = parse_clover_xml_report(xml.as_bytes(), true).unwrap();
        assert_eq!(results.len(), 1);
        let (name, coverage) = &results[0];
        assert_eq!(name, "src/a&b/Example.java");
        assert_eq!(coverage.lines, [(3, 4), (4, 0)].iter().cloned().collect());
        assert_eq!(
            coverage.branches,
            [(3, vec![true, false, false, true])]
                .iter()
                .cloned()
                .collect()
        );
        assert_eq!(
            coverage.functions["answer(boolean)@3"],
            Function {
                start: 3,
                executed: true
            }
        );
        assert!(parse_clover_xml_report(xml.as_bytes(), false).unwrap()[0]
            .1
            .branches
            .is_empty());
    }

    #[test]
    fn clover_accepts_phpunit_file_names_and_method_names() {
        let xml = br#"<coverage generated="1"><project>
          <file name="src/Example.php"><line num="2" type="method" name="answer" count="0"/><metrics conditionals="2" coveredconditionals="1"/></file>
        </project></coverage>"#;
        let results = parse_clover_xml_report(&xml[..], true).unwrap();
        assert_eq!(results[0].0, "src/Example.php");
        assert_eq!(results[0].1.lines, [(2, 0)].iter().cloned().collect());
        assert!(!results[0].1.functions["answer@2"].executed);
        assert!(results[0].1.branches.is_empty());
    }

    #[test]
    fn clover_rejects_missing_invalid_or_truncated_line_data() {
        for line in [
            r#"<line num="0" type="stmt" count="1"/>"#,
            r#"<line num="1" type="stmt" count="-1"/>"#,
            r#"<line num="1" type="cond" truecount="1"/>"#,
            r#"<line num="1" type="unknown" count="1"/>"#,
            r#"<line num="1" type="cond" truecount="18446744073709551615" falsecount="1"/>"#,
        ] {
            let xml = format!(
                r#"<coverage><project><file name="a.php">{line}</file></project></coverage>"#
            );
            assert!(
                parse_clover_xml_report(xml.as_bytes(), true).is_err(),
                "{}",
                line
            );
        }
        assert!(parse_clover_xml_report(&b"<coverage><project>"[..], true).is_err());
    }
}
