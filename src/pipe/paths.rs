//! Parse Git's NUL-delimited machine output without normalizing names.
//! An incomplete or unrecognised record cannot be treated as a clean tree.
use super::{junk, R, X};
use std::collections::BTreeSet;

fn invalid() -> X {
    X::Defer("Incomplete or ambiguous Git path inventory; checkout preserved".into())
}

fn name(field: &str) -> R<&str> {
    if field.contains(char::REPLACEMENT_CHARACTER)
        || field.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(invalid());
    }
    Ok(field)
}

fn fields(raw: &str) -> R<impl Iterator<Item = &str>> {
    if !raw.is_empty() && !raw.ends_with('\0') {
        return Err(invalid());
    }
    Ok(raw.split_terminator('\0'))
}

pub(super) fn names(raw: &str) -> R<Vec<String>> {
    let mut seen = BTreeSet::new();
    fields(raw)?
        .map(|field| {
            let path = name(field)?;
            if !seen.insert(path) {
                return Err(invalid());
            }
            Ok(path.to_owned())
        })
        .collect()
}

pub(super) struct Status<'a> {
    pub(super) modified_only: bool,
    pub(super) paths: Vec<&'a str>,
}

pub(super) fn status(raw: &str) -> R<Status<'_>> {
    let mut fields = fields(raw)?;
    let mut modified_only = true;
    let mut paths = Vec::new();
    while let Some(record) = fields.next() {
        let [x, y, b' ', ..] = *record.as_bytes() else {
            return Err(invalid());
        };
        let valid = matches!(
            (x, y),
            (b' ', b'M' | b'A' | b'D' | b'T' | b'R' | b'C')
                | (b'M' | b'T' | b'A' | b'R' | b'C', b' ' | b'M' | b'T' | b'D')
                | (b'D', b' ' | b'D' | b'U')
                | (b'A', b'A' | b'U')
                | (b'U', b'D' | b'A' | b'U')
                | (b'?', b'?')
        );
        if !valid {
            return Err(invalid());
        }
        modified_only &= (x, y) == (b' ', b'M');
        let destination = name(record.get(3..).ok_or_else(invalid)?)?;
        paths.push(destination);
        // In porcelain v1 -z the destination precedes the source. Keep
        // both sides even when one side is generated build output.
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let origin = name(fields.next().ok_or_else(invalid)?)?;
            if origin == destination {
                return Err(invalid());
            }
            paths.push(origin);
        }
    }
    Ok(Status {
        modified_only,
        paths,
    })
}

pub(super) fn parse_status_z(raw: &str) -> R<Vec<String>> {
    Ok(status(raw)?
        .paths
        .into_iter()
        .filter(|path| !junk(path))
        .map(String::from)
        .collect())
}
