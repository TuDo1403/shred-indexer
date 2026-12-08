//! The grammar of a plugin's options: `key=value` pairs, comma-separated, as typed after its name.

/// The pairs of `text` in order, each key one of `keys` and given once. The message that refuses `text` names `plugin`
/// and the keys it takes, so a plugin parses only its values.
pub fn options<'a>(
    text: &'a str,
    plugin: &str,
    keys: &[&str],
) -> Result<Vec<(&'a str, &'a str)>, String> {
    let takes = || format!("{plugin} takes {}", keys.join(", "));
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    for pair in text.split(',') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(format!("{pair:?} is not key=value: {}", takes()));
        };
        if !keys.contains(&key) {
            return Err(format!("unknown option {key:?}: {}", takes()));
        }
        if pairs.iter().any(|&(given, _)| given == key) {
            return Err(format!("{key} is given twice: {}", takes()));
        }
        pairs.push((key, value));
    }
    Ok(pairs)
}

/// The value of `key`, the only option `plugin` takes.
pub fn option<'a>(text: &'a str, plugin: &str, key: &str) -> Result<&'a str, String> {
    // Every piece of `text` has a key and a value or is refused, so there is a first pair.
    Ok(options(text, plugin, &[key])?
        .first()
        .map_or("", |pair| pair.1))
}

#[cfg(test)]
mod tests {
    use super::{option, options};

    #[test]
    fn pairs_come_in_order_and_a_bad_one_is_refused_with_what_the_plugin_takes() {
        assert_eq!(
            options("b=2,a=1", "toy", &["a", "b"]),
            Ok(vec![("b", "2"), ("a", "1")])
        );
        for (text, why) in [
            ("a", "\"a\" is not key=value: toy takes a, b"),
            ("", "\"\" is not key=value: toy takes a, b"),
            ("c=1", "unknown option \"c\": toy takes a, b"),
            ("a=1,a=2", "a is given twice: toy takes a, b"),
        ] {
            assert_eq!(
                options(text, "toy", &["a", "b"]),
                Err(why.to_owned()),
                "{text}"
            );
        }
        assert_eq!(option("a=1", "toy", "a"), Ok("1"));
        assert!(option("b=1", "toy", "a").is_err());
    }
}
