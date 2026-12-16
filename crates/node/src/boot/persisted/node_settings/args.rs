//! `-E key=value` arguments and the environment variables the stock Docker image turns into them.

/// The settings the command line names.
///
/// `-Ekey=value` and `-E key=value` are the same. As in stock, a value may be
/// empty only in a file: here it is refused, as is a missing `=`, a key named
/// twice and any other argument.
///
/// # Errors
///
/// The first argument that stock refuses, naming it.
pub fn parse(args: &[String]) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let pair = match arg.strip_prefix("-E") {
            Some("") => it
                .next()
                .ok_or_else(|| "option [-E] needs an argument".to_owned())?,
            Some(pair) => pair,
            None => return Err("unrecognized argument: only -E key=value is accepted".to_owned()),
        };
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| "a -E setting must be of the form key=value".to_owned())?;
        if key.is_empty() {
            return Err("a setting name must not be empty".to_owned());
        }
        if value.is_empty() {
            return Err(format!("setting [{key}] must not be empty"));
        }
        if out.iter().any(|(k, _)| k == key) {
            return Err(format!(
                "setting [{key}] is already set on the command line"
            ));
        }
        out.push((key.to_owned(), value.to_owned()));
    }
    Ok(out)
}

/// The environment variables that act as `-E`: a name that starts with
/// lower-case words around a dot (`^[a-z0-9_]+\.[a-z0-9_]+`) and a value that
/// is not empty. The name is kept as it is.
#[must_use]
pub fn from_environment(env: &[(String, String)]) -> Vec<(String, String)> {
    env.iter()
        .filter(|(name, value)| !value.is_empty() && dotted_lower(name))
        .cloned()
        .collect()
}

/// Whether `name` starts `[a-z0-9_]+.[a-z0-9_]+`.
fn dotted_lower(name: &str) -> bool {
    let word = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
    let Some((head, tail)) = name.split_once('.') else {
        return false;
    };
    !head.is_empty() && head.chars().all(word) && tail.chars().next().is_some_and(word)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn both_spellings_of_e_are_read() {
        let got = parse(&args(&["-Ea.b=1", "-E", "c.d=2"])).unwrap();
        assert_eq!(
            got,
            vec![("a.b".into(), "1".into()), ("c.d".into(), "2".into())]
        );
    }

    #[test]
    fn a_value_keeps_its_equals_signs() {
        let got = parse(&args(&["-Ea.b=x=y"])).unwrap();
        assert_eq!(got, vec![("a.b".into(), "x=y".into())]);
    }

    #[test]
    fn stocks_refusals_are_refused() {
        for bad in [
            args(&["-Ea.b="]),
            args(&["-Ea.b"]),
            args(&["-Ea.b=1", "-Ea.b=2"]),
            args(&["-E"]),
            args(&["--what"]),
            args(&["-E=1"]),
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn no_arguments_name_no_settings() {
        assert!(parse(&[]).unwrap().is_empty());
    }

    #[test]
    fn only_dotted_lower_case_names_with_a_value_pass() {
        let env: Vec<(String, String)> = [
            ("cluster.name", "c"),
            ("serverless.node.fs_root", "/x"),
            ("OSS_STORE", "fs"),
            ("PATH", "/bin"),
            ("nodots", "v"),
            ("empty.value", ""),
            ("Mixed.case", "v"),
            (".lead", "v"),
            ("a.", "v"),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
        let names: Vec<String> = from_environment(&env).into_iter().map(|(k, _)| k).collect();
        assert_eq!(names, vec!["cluster.name", "serverless.node.fs_root"]);
    }
}
