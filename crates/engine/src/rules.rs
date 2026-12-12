//! Rules compiled for a session: regexes built, layers flattened in priority order.

use familiar_config::{Alias, Macro, Pattern, Rules, Trigger};

use crate::KeyChord;
use crate::expand::Captures;

/// Turns a pattern into a regex. Plain text is escaped, so it matches literally.
pub fn compile_pattern(p: &Pattern) -> Result<fancy_regex::Regex, String> {
    if p.pattern.is_empty() {
        return Err("the pattern is empty".into());
    }
    let mut source = if p.regex { p.pattern.clone() } else { fancy_regex::escape(&p.pattern).into_owned() };
    if p.whole_word && !p.regex {
        // Not `\b`: that needs a word character on one side, so a pattern that starts or ends
        // with punctuation ("(OOC)") would only match when glued to a word.
        source = format!(r"(?<!\w){source}(?!\w)");
    }
    if !p.case_sensitive {
        source = format!("(?i){source}");
    }
    fancy_regex::Regex::new(&source).map_err(|e| e.to_string())
}

pub struct CompiledTrigger {
    pub layer: usize,
    pub trigger: Trigger,
    pub regex: fancy_regex::Regex,
    /// Turned off for this session because it fired too often.
    pub suspended: bool,
    pub recent_sends: std::collections::VecDeque<std::time::Instant>,
    /// How many times this trigger has matched in this session.
    pub matches: u64,
    /// When this trigger last fired (for `cooldown_ms`).
    pub last_fired: Option<std::time::Instant>,
    /// True once a `one_shot` trigger has fired in this session.
    pub spent: bool,
}

impl CompiledTrigger {
    pub fn label(&self) -> &str {
        if self.trigger.name.is_empty() { &self.trigger.matcher.pattern } else { &self.trigger.name }
    }
}

pub struct CompiledAlias {
    pub alias: Alias,
    /// For regex and substituting aliases. Other plain aliases compare the first word (or
    /// words, for a pattern with spaces in it).
    pub regex: Option<fancy_regex::Regex>,
}

impl CompiledAlias {
    fn new(alias: &Alias) -> Result<Self, String> {
        let regex = if alias.matcher.regex || alias.substitute { Some(compile_pattern(&alias.matcher)?) } else { None };
        Ok(Self { alias: alias.clone(), regex })
    }

    /// For substituting aliases: the input with every match replaced, or None if nothing
    /// matched.
    pub fn substitute(&self, input: &str, var: impl Fn(&str) -> Option<String>) -> Option<String> {
        let re = self.regex.as_ref()?;
        let mut out = String::with_capacity(input.len());
        let mut last = 0;
        for caps in re.captures_iter(input).flatten() {
            let Some(whole) = caps.get(0) else { continue };
            // An empty match would loop on the same spot and change nothing useful.
            if whole.start() == whole.end() {
                continue;
            }
            out.push_str(&input[last..whole.start()]);
            out.push_str(&crate::expand::expand(&self.alias.replacement, &Captures::from_regex(re, &caps), &var));
            last = whole.end();
        }
        (last > 0).then(|| {
            out.push_str(&input[last..]);
            out
        })
    }

    /// Returns the captures if the input matches.
    pub fn matches(&self, input: &str) -> Option<Captures> {
        match &self.regex {
            Some(re) => re.captures(input).ok().flatten().map(|c| Captures::from_regex(re, &c)),
            None => {
                let same = |a: &str, b: &str| if self.alias.matcher.case_sensitive { a == b } else { a.to_lowercase() == b.to_lowercase() };
                let mut words = input.split_whitespace();
                let mut count = 0;
                for wanted in self.alias.matcher.pattern.split_whitespace() {
                    if !same(words.next()?, wanted) {
                        return None;
                    }
                    count += 1;
                }
                (count > 0).then(|| Captures::from_words(input, count))
            }
        }
    }
}

#[derive(Default)]
pub struct CompiledRules {
    pub triggers: Vec<CompiledTrigger>,
    pub aliases: Vec<CompiledAlias>,
    pub macros: Vec<(KeyChord, Macro)>,
}

impl CompiledRules {
    /// Compiles rule layers, most specific first. Disabled rules are skipped. Rules that fail
    /// to compile are skipped too, and described in the returned errors.
    pub fn compile<'a>(layers: impl IntoIterator<Item = &'a Rules>) -> (Self, Vec<String>) {
        let mut compiled = Self::default();
        let mut errors = Vec::new();
        for (layer, rules) in layers.into_iter().enumerate() {
            for trigger in rules.triggers.iter().filter(|t| t.enabled) {
                match compile_pattern(&trigger.matcher) {
                    Ok(regex) => compiled.triggers.push(CompiledTrigger {
                        layer,
                        trigger: trigger.clone(),
                        regex,
                        suspended: false,
                        recent_sends: Default::default(),
                        matches: 0,
                        last_fired: None,
                        spent: false,
                    }),
                    Err(e) => errors.push(format!("Trigger \"{}\" was skipped: {e}", trigger.matcher.pattern)),
                }
            }
            for alias in rules.aliases.iter().filter(|a| a.enabled) {
                if alias.matcher.pattern.trim().is_empty() {
                    errors.push("An alias with an empty pattern was skipped".into());
                    continue;
                }
                match CompiledAlias::new(alias) {
                    Ok(a) => compiled.aliases.push(a),
                    Err(e) => errors.push(format!("Alias \"{}\" was skipped: {e}", alias.matcher.pattern)),
                }
            }
            for m in &rules.macros {
                match KeyChord::parse(&m.key) {
                    Some(chord) => compiled.macros.push((chord, m.clone())),
                    None => errors.push(format!("Macro with key \"{}\" was skipped: unknown key", m.key)),
                }
            }
        }
        (compiled, errors)
    }

    pub fn macro_for(&self, chord: &KeyChord) -> Option<&Macro> {
        self.macros.iter().find(|(c, _)| c.matches(chord)).map(|(_, m)| m)
    }
}

/// Describes what a trigger does with a test line, for the editor.
pub fn test_trigger(trigger: &Trigger, line: &str) -> Result<Option<String>, String> {
    if line == "/recent" { return crate::engine::review::recent(trigger).map(Some); }
    let regex = compile_pattern(&trigger.matcher)?;
    let Some(caps) = regex.captures(line).map_err(|e| e.to_string())? else { return Ok(None) };
    let mut parts = vec![format!("Matched \"{}\"", caps.get(0).map_or("", |m| m.as_str()))];
    for i in 1..caps.len() {
        if let Some(m) = caps.get(i) {
            parts.push(format!("${i} = \"{}\"", m.as_str()));
        }
    }
    if !trigger.send.is_empty() {
        let caps = Captures::from_regex(&regex, &caps);
        let sent = crate::expand::expand(&trigger.send, &caps, |_| None);
        parts.push(format!("sends \"{}\"", sent.replace('\n', "; ")));
    }
    Ok(Some(parts.join(", ")))
}

/// What an alias would send for a test input, for the editor. Ok(None) means it doesn't match.
pub fn test_alias(alias: &Alias, input: &str) -> Result<Option<Vec<String>>, String> {
    if alias.matcher.pattern.trim().is_empty() {
        return Err("the pattern is empty".into());
    }
    let compiled = CompiledAlias::new(alias)?;
    if alias.substitute {
        return Ok(compiled.substitute(input, |_| None).map(|text| text.lines().map(str::to_string).collect()));
    }
    Ok(compiled.matches(input).map(|caps| {
        crate::expand::expand(&alias.replacement, &caps, |_| None).lines().map(str::to_string).collect()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(p: &str) -> Pattern {
        Pattern { pattern: p.into(), ..Pattern::default() }
    }

    #[test]
    fn player_guide_shortcut() {
        let alias = Alias { matcher: pattern("l"), replacement: "look $1".into(), ..Alias::default() };
        assert_eq!(test_alias(&alias, "l lantern").unwrap(), Some(vec!["look lantern".into()]));
    }

    #[test]
    fn whole_words_and_aliases_of_several_words() {
        let whole = |p: &str| compile_pattern(&Pattern { whole_word: true, ..pattern(p) }).unwrap();
        assert!(whole("(OOC)").is_match("(OOC) hi").unwrap());
        assert!(whole("(OOC)").is_match("say (OOC) hi").unwrap());
        assert!(!whole("(OOC)").is_match("x(OOC)y").unwrap());
        assert!(whole("orc").is_match("an orc!").unwrap());
        assert!(!whole("orc").is_match("an orchid").unwrap());

        let alias = CompiledAlias::new(&Alias { matcher: pattern("go  home"), ..Alias::default() }).unwrap();
        assert!(alias.matches("go").is_none());
        assert!(alias.matches("go away home").is_none());
        let caps = alias.matches("Go home now  please").unwrap();
        assert_eq!(crate::expand::expand("$1|$2|$*", &caps, |_| None), "now|please|now  please");
    }

    /// The examples the rules editors offer are meant to teach, so they had better work.
    #[test]
    fn the_examples_do_what_they_say() {
        let examples = familiar_config::examples::examples();
        for m in &examples.macros {
            assert!(KeyChord::parse(&m.key).is_some(), "{} isn't a key", m.key);
        }
        let alias = |pattern: &str, input: &str| {
            let alias = examples.aliases.iter().find(|a| a.matcher.pattern == pattern).unwrap_or_else(|| panic!("no alias {pattern}"));
            test_alias(alias, input).unwrap()
        };
        let sends = |lines: &[&str]| Some(lines.iter().map(|l| l.to_string()).collect::<Vec<_>>());
        assert_eq!(alias("hi", "hi"), sends(&["say Hello, everyone!"]));
        assert_eq!(alias("hi", "high noon"), None);
        assert_eq!(alias("gt", "gt lamp Mara"), sends(&["give lamp to Mara"]));
        assert_eq!(alias("ooc", "ooc back in five"), sends(&["say (OOC) back in five"]));
        assert_eq!(alias(r"^'(.+)$", "'hello there"), sends(&["say hello there"]));
        assert_eq!(alias("brb", "say brb, tea"), sends(&["say be right back, tea"]));
        assert_eq!(alias("greet", "greet").map(|lines| lines.len()), Some(2));

        let trigger = |name: &str, line: &str| {
            let full = format!("{}{name}", familiar_config::examples::PREFIX);
            let trigger = examples.triggers.iter().find(|t| t.name == full).unwrap_or_else(|| panic!("no trigger {name}"));
            test_trigger(trigger, line).unwrap().is_some()
        };
        assert!(trigger("highlight a word", "You find treasure here."));
        assert!(!trigger("highlight a word", "A treasured memory."));
        assert!(trigger("colour the whole line and mark the tab", "Mara tells you, \"Hello.\""));
        assert!(trigger("hide a line", "The wind howls."));
        assert!(trigger("notify me, with a regular expression", "Mara pages: are you there?"));
        assert!(trigger("notify me, with a regular expression", "Oswin whispers to you, \"psst\""));
        assert!(!trigger("notify me, with a regular expression", "You hear that Mara pages: often"));
        assert!(trigger("answer, using what matched", "Oswin waves at you."));
        assert!(trigger("rewrite part of a line", "<Public> hi"));
        assert!(trigger("copy a channel to a side window", "[Chat] Mara: hi"));
        assert!(!trigger("copy a channel to a side window", "[Staff] hi"));
        assert!(trigger("send a command that uses a variable", "You feel playful."));
        // Every example is covered above; a new one needs a line here too.
        assert_eq!(examples.triggers.len(), 8);
        assert_eq!(examples.aliases.len(), 6);
    }

    #[test]
    fn plain_patterns_are_literal_and_case_insensitive() {
        let re = compile_pattern(&pattern("a.b (c)")).unwrap();
        assert!(re.is_match("xx A.B (C) yy").unwrap());
        assert!(!re.is_match("aXb (c)").unwrap());
        let re = compile_pattern(&Pattern { case_sensitive: true, ..pattern("Bob") }).unwrap();
        assert!(!re.is_match("bob").unwrap());
    }

    #[test]
    fn whole_word_and_lookaround() {
        let re = compile_pattern(&Pattern { whole_word: true, ..pattern("cat") }).unwrap();
        assert!(re.is_match("a cat sat").unwrap());
        assert!(!re.is_match("concatenate").unwrap());
        let re = compile_pattern(&Pattern { regex: true, ..pattern(r"(?<!not )ready") }).unwrap();
        assert!(re.is_match("ready").unwrap());
        assert!(!re.is_match("not ready").unwrap());
    }

    #[test]
    fn compile_reports_errors_and_skips_disabled() {
        let rules = Rules {
            triggers: vec![
                Trigger { matcher: Pattern { regex: true, ..pattern("(") }, ..Trigger::default() },
                Trigger { enabled: false, matcher: pattern("x"), ..Trigger::default() },
                Trigger { matcher: pattern("ok"), ..Trigger::default() },
            ],
            macros: vec![Macro { key: "Bogus+K".into(), command: "x".into(), insert: false }],
            ..Rules::default()
        };
        let (compiled, errors) = CompiledRules::compile([&rules]);
        assert_eq!(compiled.triggers.len(), 1);
        assert_eq!(errors.len(), 2, "{errors:?}");
    }

    #[test]
    fn plain_alias_matches_first_word_only() {
        let alias = CompiledAlias { alias: Alias { matcher: pattern("k"), ..Alias::default() }, regex: None };
        assert!(alias.matches("k orc").is_some());
        assert!(alias.matches("K").is_some());
        assert!(alias.matches("kick orc").is_none());
        assert!(alias.matches("").is_none());
    }

    #[test]
    fn alias_test() {
        let alias = Alias { matcher: pattern("k"), replacement: "kill $1\nloot".into(), ..Alias::default() };
        assert_eq!(test_alias(&alias, "k orc").unwrap(), Some(vec!["kill orc".into(), "loot".into()]));
        assert_eq!(test_alias(&alias, "look").unwrap(), None);
        let broken = Alias { matcher: Pattern { regex: true, ..pattern("(") }, ..Alias::default() };
        assert!(test_alias(&broken, "x").is_err());
    }

    #[test]
    fn trigger_test_description() {
        let t = Trigger {
            matcher: Pattern { regex: true, ..pattern(r"(\w+) attacks you") },
            send: "kill $1".into(),
            ..Trigger::default()
        };
        assert_eq!(
            test_trigger(&t, "The orc attacks you!").unwrap().unwrap(),
            "Matched \"orc attacks you\", $1 = \"orc\", sends \"kill orc\""
        );
        assert_eq!(test_trigger(&t, "nothing").unwrap(), None);
    }
}
