#[cfg(test)]
#[path = "templater_test.rs"]
mod tests;

use anyhow::Result;
use std::{
    collections::{BTreeMap, HashMap},
    sync::LazyLock,
};

pub static DOLLAR_UNFOLDER_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r#"\$\{([a-zA-Z0-9_]*|ENV\[[a-zA-Z0-9_]*\])\}"#).unwrap());

pub static HASH_UNFOLDER_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r#"#\{([a-zA-Z0-9_]*)\}"#).unwrap());

fn push_bounded(output: &mut String, part: &str, limit: usize) -> Result<()> {
    anyhow::ensure!(
        part.len() <= limit - output.len(),
        "template expansion exceeds limit of {limit} bytes"
    );
    let required = output.len() + part.len();
    if required > output.capacity() {
        let target = limit.min(required.max(output.capacity().saturating_mul(2)));
        output.reserve_exact(target - output.len());
    }
    output.push_str(part);
    Ok(())
}

fn replace_all<'a>(
    re: &regex::Regex,
    haystack: &str,
    limit: usize,
    replacement: impl Fn(&regex::Captures) -> Result<&'a str>,
) -> Result<String> {
    let mut new = String::with_capacity(haystack.len().min(limit));
    let mut last_match = 0;
    for caps in re.captures_iter(haystack) {
        let m = caps.get(0).unwrap();
        push_bounded(&mut new, &haystack[last_match..m.start()], limit)?;
        push_bounded(&mut new, replacement(&caps)?, limit)?;
        last_match = m.end();
    }
    push_bounded(&mut new, &haystack[last_match..], limit)?;
    Ok(new)
}

pub trait AnyMap<K, V> {
    fn get_from_map<Q>(&self, k: &Q) -> Option<&V>
    where
        Q: ?Sized,
        K: std::borrow::Borrow<Q> + Ord,
        Q: Ord + std::hash::Hash + Eq;
}

impl<K: Eq + std::hash::Hash, V> AnyMap<K, V> for HashMap<K, V> {
    fn get_from_map<Q>(&self, k: &Q) -> Option<&V>
    where
        Q: ?Sized,
        K: std::borrow::Borrow<Q>,
        Q: Ord + std::hash::Hash + Eq,
    {
        let zelf: &HashMap<K, V> = self;
        zelf.get::<Q>(k)
    }
}

impl<K: std::cmp::Ord, V> AnyMap<K, V> for BTreeMap<K, V> {
    fn get_from_map<Q>(&self, k: &Q) -> Option<&V>
    where
        Q: ?Sized,
        K: std::borrow::Borrow<Q> + Ord,
        Q: Ord + std::hash::Hash + Eq,
    {
        let zelf: &BTreeMap<K, V> = self;
        zelf.get::<Q>(k)
    }
}

pub fn patch_str(
    vars: &impl AnyMap<String, String>,
    s: &str,
    re: &regex::Regex,
    limit: usize,
) -> Result<String> {
    replace_all(re, s, limit, |r: &regex::Captures| {
        let r: &str = &r[1];
        vars.get_from_map(r)
            .map(|s| s.as_str())
            .or_else(|| {
                if r.starts_with("ENV[") {
                    Some("")
                } else {
                    None
                }
            })
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "unknown variable `{}`",
                    genlayer_calldata::elide::UserLogStr(r)
                )
            })
    })
}

fn patch_value(
    vars: &HashMap<String, String>,
    v: serde_json::Value,
    re: &regex::Regex,
    expand_keys: bool,
) -> Result<serde_json::Value> {
    use serde_json::Value;

    Ok(match v {
        Value::String(s) => Value::String(patch_str(vars, &s, re, usize::MAX)?),
        Value::Array(a) => Value::Array(
            a.into_iter()
                .map(|a| patch_value(vars, a, re, expand_keys))
                .collect::<Result<_>>()?,
        ),
        Value::Object(ob) => Value::Object(
            ob.into_iter()
                .map(|(k, v)| {
                    let k = if expand_keys {
                        patch_str(vars, &k, re, usize::MAX)?
                    } else {
                        k
                    };
                    Ok((k, patch_value(vars, v, re, expand_keys)?))
                })
                .collect::<Result<_>>()?,
        ),
        x => x,
    })
}

/// Like [`patch_json`], but also expands mapping keys
pub fn patch_config(
    vars: &HashMap<String, String>,
    v: serde_json::Value,
    re: &regex::Regex,
) -> Result<serde_json::Value> {
    patch_value(vars, v, re, true)
}

pub fn patch_json(
    vars: &HashMap<String, String>,
    v: serde_json::Value,
    re: &regex::Regex,
) -> Result<serde_json::Value> {
    patch_value(vars, v, re, false)
}
