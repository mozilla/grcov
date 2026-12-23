use super::{get_xml_attribute, ParserError};
use quick_xml::events::BytesStart;
use std::collections::BTreeMap;

pub(super) struct BranchLine {
    pub(super) number: u32,
    covered: usize,
    total: usize,
    conditions: BTreeMap<u32, Option<bool>>,
}

impl BranchLine {
    pub(super) fn new(event: &BytesStart<'_>, number: u32) -> Result<Self, ParserError> {
        let value = get_xml_attribute(event, "condition-coverage")?;
        let counts = value
            .rsplit_once('(')
            .and_then(|(_, counts)| counts.strip_suffix(')'))
            .and_then(|counts| counts.split_once('/'))
            .ok_or_else(|| {
                ParserError::InvalidRecord(format!(
                    "Expected covered/total branch counts in '{value}'"
                ))
            })?;
        let covered = counts.0.parse()?;
        let total = counts.1.parse()?;
        if covered > total {
            return Err(ParserError::InvalidRecord(format!(
                "Invalid Cobertura branch counts: {value}"
            )));
        }
        Ok(Self {
            number,
            covered,
            total,
            conditions: BTreeMap::new(),
        })
    }

    pub(super) fn condition(&mut self, event: &BytesStart<'_>) -> Result<(), ParserError> {
        let number = get_xml_attribute(event, "number")?.parse()?;
        let value = get_xml_attribute(event, "coverage")?;
        let percent: f64 = match value.as_str() {
            "0" => 0.0,
            "1" => 100.0,
            _ => value
                .strip_suffix('%')
                .and_then(|percent| percent.parse().ok())
                .filter(|percent| (0.0..=100.0).contains(percent))
                .ok_or_else(|| {
                    ParserError::InvalidRecord(format!("Invalid condition coverage: {value}"))
                })?,
        };
        let covered = match percent {
            0.0 => Some(false),
            100.0 => Some(true),
            _ => None,
        };
        if self.conditions.insert(number, covered).is_some() {
            return Err(ParserError::InvalidRecord(format!(
                "Duplicate condition number: {number}"
            )));
        }
        Ok(())
    }

    pub(super) fn coverage(self) -> Result<(Vec<bool>, bool), ParserError> {
        if self.conditions.len() == self.total && self.conditions.values().all(Option::is_some) {
            // merge_results matches branches by index. Never renumber a gap or
            // fill it with an invented uncovered branch.
            let mut branches = Vec::with_capacity(self.total);
            for (number, covered) in self.conditions {
                if number as usize != branches.len() {
                    return Err(ParserError::InvalidRecord(format!(
                        "Cobertura line {}: expected condition {}, found {number}",
                        self.number,
                        branches.len()
                    )));
                }
                branches.push(covered.unwrap());
            }
            if branches.iter().filter(|&&covered| covered).count() != self.covered {
                return Err(ParserError::InvalidRecord(
                    "Condition coverage disagrees with line branch counts".into(),
                ));
            }
            return Ok((branches, false));
        }
        // Aggregate counts do not identify which branches were taken. Preserve
        // the totals, as for JaCoCo, and warn the caller about merging limits.
        let mut branches = Vec::new();
        branches
            .try_reserve_exact(self.total)
            .map_err(|error| ParserError::InvalidData(error.to_string()))?;
        branches.resize(self.covered, true);
        branches.resize(self.total, false);
        Ok((branches, self.covered != 0 && self.covered != self.total))
    }
}
