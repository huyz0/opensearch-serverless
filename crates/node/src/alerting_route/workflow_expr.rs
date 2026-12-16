//! The boolean expression of a chained alert trigger: `monitor[id=X]` is
//! true when delegate X triggered in the run, joined by `&&` and `||`, negated
//! by `!`, grouped by parentheses. Whitespace is not significant; anything
//! else is the plugin's "Error while processing the trigger expression".

/// What an expression came to, and the delegate ids it names.
pub(super) struct Evaluated {
    pub(super) triggered: bool,
    pub(super) named: Vec<String>,
}

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
    triggered: &'a [String],
    named: Vec<String>,
}

impl Parser<'_> {
    fn eat(&mut self, token: &str) -> bool {
        let rest = self.text.get(self.at..).unwrap_or_default();
        let hit = rest.starts_with(token.as_bytes());
        if hit {
            self.at = self.at.saturating_add(token.len());
        }
        hit
    }

    fn or(&mut self) -> Option<bool> {
        let mut value = self.and()?;
        while self.eat("||") {
            // Both sides are parsed: the names of the whole expression are kept.
            let right = self.and()?;
            value |= right;
        }
        Some(value)
    }

    fn and(&mut self) -> Option<bool> {
        let mut value = self.unary()?;
        while self.eat("&&") {
            let right = self.unary()?;
            value &= right;
        }
        Some(value)
    }

    fn unary(&mut self) -> Option<bool> {
        if self.eat("!") {
            return self.unary().map(|v| !v);
        }
        let value = self.primary()?;
        // `monitor[id=x]==true` reads as the monitor alone.
        if self.eat("==") {
            return self.eat("true").then_some(value);
        }
        Some(value)
    }

    fn primary(&mut self) -> Option<bool> {
        if self.eat("(") {
            let value = self.or()?;
            return self.eat(")").then_some(value);
        }
        if !self.eat("monitor[") {
            return None;
        }
        let rest = self.text.get(self.at..)?;
        let close = rest.iter().position(|b| *b == b']')?;
        let inner = std::str::from_utf8(rest.get(..close)?).ok()?;
        self.at = self.at.saturating_add(close).saturating_add(1);
        let (key, value) = inner.split_once('=')?;
        if key != "id" {
            // Another way to name a monitor selects none of the delegates.
            return Some(false);
        }
        // ALLOC: one id an expression names, at most the expression's length.
        self.named.push(value.to_owned());
        Some(self.triggered.iter().any(|t| t == value))
    }
}

/// The expression `source` over the delegates that `triggered`, or the text
/// of the plugin's error for one that does not parse.
pub(super) fn evaluate(source: &str, triggered: &[String]) -> Result<Evaluated, String> {
    // ALLOC: the expression without its whitespace, at most its own length.
    let text: String = source.chars().filter(|c| !c.is_whitespace()).collect();
    let mut parser = Parser {
        text: text.as_bytes(),
        at: 0,
        triggered,
        named: Vec::new(),
    };
    match parser.or() {
        Some(value) if parser.at == text.len() => Ok(Evaluated {
            triggered: value,
            named: parser.named,
        }),
        // ALLOC: error path; one message.
        _ => Err(format!(
            "Error while processing the trigger expression '{text}'"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::evaluate;

    fn run(source: &str, triggered: &[&str]) -> Result<bool, String> {
        let triggered: Vec<String> = triggered.iter().map(|t| (*t).to_owned()).collect();
        evaluate(source, &triggered).map(|e| e.triggered)
    }

    #[test]
    fn operators_group_and_negate_over_the_delegates_that_triggered() {
        assert_eq!(run("monitor[id=a] && monitor[id=b]", &["a"]), Ok(false));
        assert_eq!(run("monitor[id=a] || monitor[id=b]", &["a"]), Ok(true));
        assert_eq!(run("monitor[id=a] && !monitor[id=b]", &["a"]), Ok(true));
        assert_eq!(run("!monitor[id=a]", &[]), Ok(true));
        assert_eq!(
            run("(monitor[id=a] || monitor[id=b]) && monitor[id=a]", &["b"]),
            Ok(false)
        );
        assert_eq!(
            run("monitor[ id = a ]  &&  monitor[id=c]", &["a", "c"]),
            Ok(true)
        );
        assert_eq!(run("monitor[id=a] == true", &["a"]), Ok(true));
    }

    #[test]
    fn another_key_or_an_unknown_id_selects_nothing() {
        assert_eq!(run("monitor[name=a]", &["a"]), Ok(false));
        assert_eq!(run("monitor[id=zzz]", &["a"]), Ok(false));
    }

    #[test]
    fn what_is_not_an_expression_is_the_plugins_error_with_the_whitespace_removed() {
        for source in [
            "true",
            "1 == 1",
            "monitor[id=a] &&",
            "monitor[id=a] == false",
            "(monitor[id=a]",
            "monitor[id=a]) x",
            "",
        ] {
            let compact: String = source.split_whitespace().collect();
            assert_eq!(
                run(source, &["a"]),
                Err(format!(
                    "Error while processing the trigger expression '{compact}'"
                )),
                "{source}"
            );
        }
    }

    #[test]
    fn the_ids_an_expression_names_are_returned() {
        let e = evaluate("monitor[id=a] || !monitor[id=b]", &[]).expect("parses");
        assert_eq!(e.named, ["a", "b"]);
    }
}
