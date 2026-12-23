use super::{CovResult, ItemFormat, ParserError};
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use std::io::{BufRead, BufReader, Read};

pub(crate) fn xml_report_format(reader: impl Read) -> Option<ItemFormat> {
    let mut reader = Reader::from_reader(BufReader::new(reader));
    reader.config_mut().expand_empty_elements = true;
    let mut buffer = Vec::new();
    let mut root = None;
    let mut jacoco = false;
    loop {
        match reader.read_event_into(&mut buffer).ok()? {
            Event::DocType(e) => jacoco = e.contains("-//JACOCO//DTD"),
            Event::Start(e) => match (root, e.local_name().into_inner()) {
                (None, "report") if jacoco => return Some(ItemFormat::JacocoXml),
                (None, "coverage") => {
                    if attribute(&e, "clover").ok()?.is_some() {
                        return Some(ItemFormat::CloverXml);
                    }
                    if attribute(&e, "line-rate").ok()?.is_some() {
                        return Some(ItemFormat::CoberturaXml);
                    }
                    root = Some("coverage");
                }
                (Some("coverage"), "project" | "testproject") => {
                    return Some(ItemFormat::CloverXml);
                }
                (Some("coverage"), "sources" | "packages") => {
                    return Some(ItemFormat::CoberturaXml);
                }
                _ => return None,
            },
            Event::Eof | Event::End(_) => return None,
            _ => {}
        }
        buffer.clear();
    }
}

pub(super) fn attribute(event: &BytesStart<'_>, name: &str) -> Result<Option<String>, ParserError> {
    event
        .try_get_attribute(name)?
        .map(|attribute| {
            Ok(attribute
                .normalized_value(XmlVersion::Implicit1_0)?
                .into_owned())
        })
        .transpose()
}

pub(super) fn line_number(event: &BytesStart<'_>, name: &str) -> Result<u32, ParserError> {
    let number = super::get_xml_attribute(event, name)?.parse()?;
    if number == 0 {
        return Err(ParserError::InvalidRecord(
            "Line number must be positive".into(),
        ));
    }
    Ok(number)
}

pub(super) fn record_line(result: &mut CovResult, line: u32, hits: u64) {
    result
        .lines
        .entry(line)
        .and_modify(|count| *count = (*count).max(hits))
        .or_insert(hits);
}

pub(super) struct CoverageReader<R> {
    reader: Reader<R>,
    buffer: Vec<u8>,
    depth: usize,
    complete: bool,
}

impl<R: BufRead> CoverageReader<R> {
    pub fn new(reader: R) -> Self {
        let mut reader = Reader::from_reader(reader);
        reader.config_mut().expand_empty_elements = true;
        Self {
            reader,
            buffer: Vec::new(),
            depth: 0,
            complete: false,
        }
    }

    pub fn read_event(&mut self) -> Result<Event<'_>, ParserError> {
        self.buffer.clear();
        let event = self.reader.read_event_into(&mut self.buffer)?;
        match &event {
            Event::Start(e) => {
                if self.complete || (self.depth == 0 && e.local_name().into_inner() != "coverage") {
                    return Err(ParserError::InvalidRecord(
                        "Expected a single coverage root".into(),
                    ));
                }
                self.depth += 1;
            }
            Event::End(_) => {
                self.depth = self.depth.checked_sub(1).ok_or_else(|| {
                    ParserError::InvalidRecord("Unexpected closing element".into())
                })?;
                self.complete = self.depth == 0;
            }
            Event::Eof if !self.complete => {
                return Err(ParserError::InvalidRecord("Incomplete coverage XML".into()))
            }
            Event::Text(e)
                if self.depth == 0 && !e.xml_content(XmlVersion::Implicit1_0).trim().is_empty() =>
            {
                return Err(ParserError::InvalidRecord(
                    "Text outside coverage root".into(),
                ));
            }
            Event::CData(_) | Event::GeneralRef(_) if self.depth == 0 => {
                return Err(ParserError::InvalidRecord(
                    "Content outside coverage root".into(),
                ));
            }
            _ => {}
        }
        Ok(event)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn coverage_readers_reject_incomplete_or_multiple_documents() {
        for xml in [
            "",
            "<other/>",
            "<coverage>",
            "<coverage><project></coverage>",
            "<coverage/><coverage/>",
            "<coverage/>garbage",
            "<coverage/><![CDATA[garbage]]>",
        ] {
            assert!(
                super::super::parse_clover_xml_report(xml.as_bytes(), true).is_err(),
                "{}",
                xml
            );
            assert!(
                super::super::parse_cobertura_xml_report(xml.as_bytes(), None, true).is_err(),
                "{}",
                xml
            );
        }
    }
}
