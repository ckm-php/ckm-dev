//! A site's URL rewrite (D51): a preset or custom Nginx rules inside its server block. [`check`]
//! keeps them inside that block; it is not a sandbox.

use std::str::Chars;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result, escape_untrusted};

/// Extensionless URLs: a would-be 404 is retried with `.php`.
const CLEAN_URLS: &str = "\
location / {
    error_page 404 = @php_extensionless;
}
location @php_extensionless {
    rewrite ^(.*[^/])$ $1.php last;
    return 404;
}
";

/// The front-controller convention: unknown paths go to `index.php`.
const FRONT_CONTROLLER: &str = "\
location / {
    try_files $uri $uri/ /index.php?$query_string;
}
";

const MAX_BYTES: usize = 16 * 1024;

/// What a site does with a request's URL.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "preset", rename_all = "snake_case", from = "Stored")]
pub enum Rewrite {
    CleanUrls,
    FrontController,
    None,
    Custom { rules: String },
}

/// serde accepts unknown keys in a unit variant, so each preset is a field-less struct variant.
#[derive(Deserialize)]
#[serde(tag = "preset", rename_all = "snake_case", deny_unknown_fields)]
enum Stored {
    CleanUrls {},
    FrontController {},
    None {},
    Custom { rules: String },
}

impl From<Stored> for Rewrite {
    fn from(stored: Stored) -> Self {
        match stored {
            Stored::CleanUrls {} => Self::CleanUrls,
            Stored::FrontController {} => Self::FrontController,
            Stored::None {} => Self::None,
            Stored::Custom { rules } => Self::Custom { rules },
        }
    }
}

impl Rewrite {
    /// The id the store and the window name it by.
    pub fn preset_id(&self) -> &'static str {
        match self {
            Self::CleanUrls => "clean_urls",
            Self::FrontController => "front_controller",
            Self::None => "none",
            Self::Custom { .. } => "custom",
        }
    }

    /// The text the site's server block gets.
    pub fn rules(&self) -> &str {
        match self {
            Self::CleanUrls => CLEAN_URLS,
            Self::FrontController => FRONT_CONTROLLER,
            Self::None => "",
            Self::Custom { rules } => rules,
        }
    }

    /// `custom` needs `rules` that pass [`check`]; presets take none.
    pub fn from_preset(id: &str, rules: Option<String>) -> Result<Self> {
        let preset = match id {
            "clean_urls" => Self::CleanUrls,
            "front_controller" => Self::FrontController,
            "none" => Self::None,
            "custom" => {
                let rules = rules.ok_or_else(|| {
                    Error::Internal("a custom URL rewrite needs its rules".to_owned())
                })?;
                check(&rules)?;
                return Ok(Self::Custom { rules });
            }
            other => {
                return Err(Error::Internal(format!(
                    "{} is not a URL rewrite preset",
                    escape_untrusted(other)
                )));
            }
        };
        if rules.is_some() {
            return Err(Error::Internal(format!(
                "the {id} URL rewrite takes no rules of its own"
            )));
        }
        Ok(preset)
    }
}

/// One rewrite the window offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Preset {
    pub id: &'static str,
    pub label: &'static str,
    pub rules: &'static str,
}

/// The presets, the default first.
pub const PRESETS: [Preset; 3] = [
    Preset {
        id: "clean_urls",
        label: "Clean URLs (.php)",
        rules: CLEAN_URLS,
    },
    Preset {
        id: "front_controller",
        label: "Front controller (index.php; Laravel, Symfony, WordPress)",
        rules: FRONT_CONTROLLER,
    },
    Preset {
        id: "none",
        label: "None",
        rules: "",
    },
];

/// Refuses rules that are too long, unbalanced, close the site block or use CK Dev's directives.
pub fn check(rules: &str) -> Result<()> {
    if rules.len() > MAX_BYTES {
        return Err(Error::Internal(format!(
            "the rules are longer than {} KiB",
            MAX_BYTES / 1024
        )));
    }
    if let Some((index, _)) = rules
        .split('\n')
        .enumerate()
        .find(|(_, line)| line.chars().any(|c| c.is_control() && c != '\t'))
    {
        return Err(Error::Internal(format!(
            "line {} holds a control character; only tabs and line breaks (not CR) are allowed",
            index + 1
        )));
    }
    Lexer::new(rules).run().map_err(Error::Internal)
}

/// Lines of checked `rules` that start inside a quoted word, where indenting would change it.
pub(crate) fn continued_lines(rules: &str) -> Vec<usize> {
    let mut lexer = Lexer::new(rules);
    // Checked rules always lex to the end.
    let _ = lexer.run();
    lexer.continued
}

/// Splits words the way `ngx_conf_read_token` does, so braces count the same here and in Nginx.
struct Lexer<'a> {
    chars: Chars<'a>,
    line: usize,
    depth: usize,
    statement: Option<usize>,
    continued: Vec<usize>,
}

impl<'a> Lexer<'a> {
    fn new(rules: &'a str) -> Self {
        Self {
            chars: rules.chars(),
            line: 1,
            depth: 0,
            statement: None,
            continued: Vec::new(),
        }
    }

    fn bump(&mut self) -> Option<char> {
        let next = self.chars.next();
        if next == Some('\n') {
            self.line += 1;
        }
        next
    }

    fn run(&mut self) -> std::result::Result<(), String> {
        while let Some(c) = self.bump() {
            match c {
                ' ' | '\t' | '\n' => {}
                ';' => self.statement = None,
                '{' => self.open(),
                '}' => self.close()?,
                '#' => while self.bump().is_some_and(|c| c != '\n') {},
                '"' | '\'' => self.quoted(c)?,
                _ => self.word(c)?,
            }
        }
        if self.depth > 0 {
            return Err("a '{' is never closed".to_owned());
        }
        match self.statement {
            Some(line) => Err(format!("line {line}: the last statement has no ';'")),
            None => Ok(()),
        }
    }

    fn open(&mut self) {
        self.depth += 1;
        self.statement = None;
    }

    fn close(&mut self) -> std::result::Result<(), String> {
        self.depth = self.depth.checked_sub(1).ok_or_else(|| {
            format!(
                "the '}}' on line {} would close the site's own block",
                self.line
            )
        })?;
        self.statement = None;
        Ok(())
    }

    fn escaped(&mut self, word: &mut String) {
        match self.bump() {
            Some(c @ ('"' | '\'' | '\\')) => word.push(c),
            Some('t') => word.push('\t'),
            Some('r') => word.push('\r'),
            Some('n') => word.push('\n'),
            Some(c) => {
                if c == '\n' {
                    self.continued.push(self.line);
                }
                word.push('\\');
                word.push(c);
            }
            None => word.push('\\'),
        }
    }

    fn word(&mut self, first: char) -> std::result::Result<(), String> {
        let line = self.line;
        let mut word = String::new();
        let mut variable = false;
        let mut next = Some(first);
        while let Some(c) = next {
            if c == '{' && variable {
                word.push(c);
            } else {
                variable = c == '$';
                match c {
                    '\\' => self.escaped(&mut word),
                    ' ' | '\t' | '\n' => return self.directive(&word, line),
                    ';' => {
                        self.directive(&word, line)?;
                        self.statement = None;
                        return Ok(());
                    }
                    '{' => {
                        self.directive(&word, line)?;
                        self.open();
                        return Ok(());
                    }
                    _ => word.push(c),
                }
            }
            next = self.bump();
        }
        self.directive(&word, line)
    }

    fn quoted(&mut self, quote: char) -> std::result::Result<(), String> {
        let line = self.line;
        let mut word = String::new();
        loop {
            match self.bump() {
                None => return Err(format!("the quote opened on line {line} is never closed")),
                Some('\\') => self.escaped(&mut word),
                Some(c) if c == quote => break,
                Some(c) => {
                    if c == '\n' {
                        self.continued.push(self.line);
                    }
                    word.push(c);
                }
            }
        }
        self.directive(&word, line)?;
        match self.bump() {
            None | Some(' ' | '\t' | '\n') => Ok(()),
            Some(';') => {
                self.statement = None;
                Ok(())
            }
            Some('{') => {
                self.open();
                Ok(())
            }
            // `if ($a = "b")`: `)` starts the next word.
            Some(')') => self.word(')'),
            Some(c) => Err(format!(
                "line {} has '{}' right after a closing quote",
                self.line,
                escape_untrusted(&c.to_string())
            )),
        }
    }

    /// The first word of a statement names the directive.
    fn directive(&mut self, word: &str, line: usize) -> std::result::Result<(), String> {
        if self.statement.is_some() {
            return Ok(());
        }
        self.statement = Some(line);
        if refused(word) {
            return Err(format!(
                "line {line}: the '{}' directive is not allowed in a site's URL rewrite",
                escape_untrusted(word)
            ));
        }
        Ok(())
    }
}

/// Directives that change what is served, read files, run code or override CK Dev's.
fn refused(name: &str) -> bool {
    matches!(
        name,
        "root"
            | "alias"
            | "include"
            | "load_module"
            | "server"
            | "listen"
            | "server_name"
            | "ssl_certificate"
            | "ssl_certificate_key"
            | "access_log"
            | "error_log"
            | "perl"
            | "js_import"
    ) || name.starts_with("lua_")
        || name.contains("_by_lua")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(rules: &str) -> String {
        check(rules).expect_err(rules).to_string()
    }

    #[test]
    fn a_refused_directive_is_named_with_its_line() {
        for name in [
            "root",
            "alias",
            "include",
            "load_module",
            "server",
            "listen",
            "server_name",
            "ssl_certificate",
            "ssl_certificate_key",
            "access_log",
            "error_log",
            "perl",
            "js_import",
            "lua_code_cache",
            "content_by_lua_block",
        ] {
            let error = refusal(&format!("# a comment\n{name} x;\n"));
            assert!(error.starts_with("line 2: "), "{error}");
            assert!(error.contains(&format!("'{name}'")), "{error}");
        }
        for rules in [
            "location /a {\n    if ($uri) { root /etc; }\n}",
            "\"root\" /etc;",
            "'include' /etc/passwd;",
            "return 404; alias /etc/;",
            "location /a { } root /etc;",
            "root",
            "if ($a = \"b\") { root /etc; }",
        ] {
            refusal(rules);
        }
    }

    #[test]
    fn braces_and_quotes_are_read_as_nginx_reads_them() {
        for rules in [
            // Would close the server block.
            "}\nserver {",
            "location / { } }",
            // Ordinary characters inside a word.
            "set $a b#; }",
            "set $a b\"; }",
            // An escaped quote does not open one.
            "set $a \\\"; }",
            "set $a \"b\\\"; location / {",
            "location / {",
            "return 200 \"never closed;",
            "set $a 'b'c;",
            // Not after `$`, so `{` opens a block.
            "location /a$b{",
        ] {
            refusal(rules);
        }
        for rules in [
            // Not directives.
            "# root /etc; }\n",
            "return 200 \"root } include\";",
            "add_header X-Note 'access_log off; {';",
            "set $a root;",
            // `{` after `$` is part of the word.
            "set $a ${host}x;",
            "set $a b\\}\\{;",
        ] {
            check(rules).unwrap_or_else(|error| panic!("{rules}: {error}"));
        }
    }

    #[test]
    fn lines_that_continue_a_word_are_named() {
        let rules = "# a \"comment\n\
                     add_header X-A \"one\n\
                     two\n\
                     \n\
                     \";\n\
                     set $a b\\\n\
                     c;\n\
                     return 204;\n";
        check(rules).unwrap();
        assert_eq!(continued_lines(rules), [3, 4, 5, 7]);
        for preset in PRESETS {
            assert!(continued_lines(preset.rules).is_empty());
        }
    }

    #[test]
    fn a_last_statement_without_a_semicolon_is_refused_with_its_line() {
        for rules in [
            "return 404",
            "return 404\n# the end\n",
            "location / { }\nreturn 404",
        ] {
            let line = if rules.starts_with("location") { 2 } else { 1 };
            let error = refusal(rules);
            assert!(
                error.contains(&format!("line {line}: the last statement has no ';'")),
                "{error}"
            );
        }
    }

    #[test]
    fn long_text_and_control_characters_are_refused() {
        check(&"#".repeat(MAX_BYTES)).unwrap();
        assert!(refusal(&"#".repeat(MAX_BYTES + 1)).contains("16 KiB"));
        for rules in ["a;\nb\0;", "a;\nb;\r\n", "a;\n\u{1b}[0m;"] {
            assert!(refusal(rules).starts_with("line 2 "), "{rules:?}");
        }
    }

    #[test]
    fn realistic_rules_and_the_presets_pass() {
        check(
            "# A single-page app with an API.\n\
             location /api/ {\n\ttry_files $uri /api/index.php?$query_string;\n}\n\
             location ~* \"^/assets/.{8,}$\" {\n    expires 30d;\n}\n\
             if ($request_method = 'OPTIONS') { return 204; }\n\
             location / {\n    try_files $uri /index.html;\n}\n",
        )
        .unwrap();
        for preset in PRESETS {
            check(preset.rules).unwrap();
            let rewrite = Rewrite::from_preset(preset.id, None).unwrap();
            assert_eq!(rewrite.preset_id(), preset.id);
            assert_eq!(rewrite.rules(), preset.rules);
        }
        assert!(Rewrite::from_preset("none", Some("return 404;".to_owned())).is_err());
        assert!(Rewrite::from_preset("custom", None).is_err());
        assert!(Rewrite::from_preset("custom", Some("root /;".to_owned())).is_err());
        assert!(Rewrite::from_preset("clean-urls", None).is_err());
    }
}
