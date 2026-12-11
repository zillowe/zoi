use std::sync::LazyLock;

use anyhow::{Result, anyhow};
use regex::Regex;
use semver::VersionReq;

/// A parsed dependency specification.
///
/// This represents a requirement for another package, which may be managed by
/// Zoi or an external package manager (e.g. `apt`, `brew`, `npm`).
#[derive(Debug)]
pub struct Dependency<'a> {
    /// The name of the package manager responsible for this dependency (e.g.
    /// "zoi", "apt").
    pub manager: &'a str,
    /// The name of the package in the target ecosystem.
    pub package: &'a str,
    /// A semver version requirement, if applicable.
    pub req: Option<VersionReq>,
    /// The raw version string or channel name (e.g. "1.2.3", "stable").
    pub version_str: Option<String>,
    /// An optional description of the dependency.
    pub description: Option<&'a str>
}

/// Regex for parsing a dependency string into package+version and an optional
/// description.
static DEP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?P<pkg_and_ver>.+?)(?::(?P<desc>[^:].*))?$")
        .expect("Static DEP_RE regex is valid")
});

/// Regex for parsing a package+version string into package name and version
/// requirement.
static VER_RE: LazyLock<Regex> = LazyLock::new(|| {
    // Matches package name and optional version.
    // Supports scoped packages (@repo/name) and versions (@ver, =ver, etc.)
    Regex::new(r"^(?P<pkg>@[^@/]+/[^@]+|[^@=><~^]+)(?P<ver>@.+|[=><~^].+)?$")
        .expect("Static VER_RE regex is valid")
});

/// Regex for Zoi dependencies, which may name a sub-package and a registry:
/// `[#handle@]@repo/name[:sub][@version|<op>version][:description]`.
///
/// A sub-package is a single token without whitespace (e.g. `libgcc`,
/// `libstdc++`); anything after a colon that does not form such a token is the
/// description (e.g. `@core/bubblewrap:for building pure packages`). The
/// version may contain spaces, as in comma-separated ranges like
/// `@>=1.0, <2.0`, and ends at the next colon.
static ZOI_DEP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?P<pkg>(?:#[^@:\s/]+)?@?[^@:\s=><~^]+(?::[A-Za-z0-9][A-Za-z0-9+._-]*)?)(?P<ver>@[^:]+|[=><~^][^:]*)?(?::(?P<desc>.*))?$"
    )
    .expect("Static ZOI_DEP_RE regex is valid")
});

/// External package-manager command templates interpolate these components as
/// shell words, so reject shell-control syntax before executing a template.
static EXTERNAL_PACKAGE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^@?[A-Za-z0-9][^\s'"`$\\;|&(){}\[\]<>*?!~]*$"#)
        .expect("Static external package regex is valid")
});

/// Versions may begin with the `SemVer` `=`, `^`, or `~` operators while still
/// being safe to interpolate in an external package-manager command.
static EXTERNAL_VERSION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^[=^~]?[A-Za-z0-9][^\s'"`$\\;|&(){}\[\]<>*?!~]*$"#)
        .expect("Static external version regex is valid")
});

/// Parses a dependency string into its constituent parts.
///
/// The expected format is `manager:package[@version][:description]`.
/// If the manager is omitted, it defaults to "zoi". Zoi dependencies may also
/// name a sub-package and a registry handle:
/// `zoi:[#handle@]@repo/name[:sub][@version][:description]`, where `sub` is a
/// single token without whitespace and is kept as part of `package`.
///
/// Arguments:
/// - `dep_str`: The raw dependency string from a package definition.
/// - `is_known_manager`: A closure that determines if a prefix should be
///   treated as a manager name.
///
/// # Errors
///
/// Returns an error if the dependency string is invalid, the package name is
/// missing, or if the version requirement is malformed for the "zoi" manager.
pub fn parse_dependency_string(
    dep_str: &str,
    is_known_manager: impl Fn(&str) -> bool
) -> Result<Dependency<'_>> {
    let (manager, rest) = match dep_str.split_once(':') {
        Some((m, r)) if !m.is_empty() && is_known_manager(m) => (m, r),
        _ => ("zoi", dep_str)
    };

    let rest = rest.trim();
    if rest.is_empty() {
        return Err(anyhow!("Invalid dependency string: {dep_str}"));
    }

    let (package, mut version_str, description) = if manager == "zoi" {
        // Zoi dependencies keep their sub-package (`@core/gcc:libgcc`) as part
        // of the package, so it reaches source resolution instead of being
        // mistaken for a description.
        let caps = ZOI_DEP_RE.captures(rest).ok_or_else(|| {
            anyhow!("Failed to parse Zoi dependency string: {rest}")
        })?;
        let package = caps
            .name("pkg")
            .ok_or_else(|| {
                anyhow!("Regex matched but pkg group not found in '{rest}'")
            })?
            .as_str()
            .trim();
        let version_str = caps
            .name("ver")
            .map(|m| m.as_str().trim().to_string())
            .filter(|v| !v.is_empty());
        let description = caps
            .name("desc")
            .map(|m| m.as_str().trim())
            .filter(|d| !d.is_empty());
        (package, version_str, description)
    } else {
        let caps = DEP_RE.captures(rest).ok_or_else(|| {
            anyhow!("Failed to parse dependency string: {rest}")
        })?;

        let package_and_version = caps
            .name("pkg_and_ver")
            .ok_or_else(|| {
                anyhow!(
                    "Regex matched but pkg_and_ver group not found in '{rest}'"
                )
            })?
            .as_str()
            .trim();
        let description = caps.name("desc").map(|m| m.as_str().trim());

        let ver_caps =
            VER_RE.captures(package_and_version).ok_or_else(|| {
                anyhow!(
                    "Failed to parse package and version from: \
                     {package_and_version}"
                )
            })?;

        let package = ver_caps
            .name("pkg")
            .ok_or_else(|| {
                anyhow!(
                    "Regex matched but pkg group not found in \
                     '{package_and_version}'"
                )
            })?
            .as_str()
            .trim();
        let version_str = ver_caps.name("ver").map(|m| m.as_str().to_string());
        (package, version_str, description)
    };

    if let Some(v) = &version_str
        && v.starts_with('@')
    {
        version_str = Some(v[1..].to_string());
    }

    let req = if let Some(v_str) = &version_str {
        let req_parse_str = if v_str
            .chars()
            .next()
            .ok_or_else(|| anyhow!("Empty version string"))?
            .is_ascii_digit()
        {
            format!("={v_str}")
        } else {
            v_str.clone()
        };

        if manager == "zoi" && VersionReq::parse(&req_parse_str).is_err() {
            None
        } else {
            Some(VersionReq::parse(&req_parse_str)?)
        }
    } else {
        None
    };

    if manager != "zoi"
        && (!EXTERNAL_PACKAGE_RE.is_match(package)
            || version_str
                .as_ref()
                .is_some_and(|version| !EXTERNAL_VERSION_RE.is_match(version)))
    {
        return Err(anyhow!(
            "External dependency package names and versions may not contain \
             shell-control syntax: {dep_str}"
        ));
    }

    Ok(Dependency {
        manager,
        package,
        req,
        version_str,
        description
    })
}

/// A boolean ("rich") dependency expression, like RPM's: written in
/// parentheses, with plain dependency strings as its terms.
///
/// ```text
/// (zoi:@core/openssl or zoi:@core/libressl)
/// (zoi:@core/foo-gtk if zoi:@core/gtk4 else zoi:@core/foo-tui)
/// ((zoi:@core/a and zoi:@core/b) unless native:libfoo):description
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepExpr {
    /// A plain dependency string (`zoi:@core/foo@>=1.2`, `native:openssl`).
    Term(String),
    /// Exactly one alternative is needed; the solver prefers one that is
    /// already installed, else the first that can be satisfied.
    Or(Vec<DepExpr>),
    /// All of them are needed.
    And(Vec<DepExpr>),
    /// All of them are needed, together (Zoi has no capabilities, so this
    /// is `and`; on the same package the version ranges intersect).
    With(Vec<DepExpr>),
    /// `then` is needed when `condition` holds, else `otherwise`.
    If {
        /// What is needed when the condition holds.
        then: Box<DepExpr>,
        /// Whether the named packages are installed or being installed.
        condition: Box<DepExpr>,
        /// What is needed when it does not hold.
        otherwise: Option<Box<DepExpr>>
    },
    /// `then` is needed unless `condition` holds, else `otherwise`.
    Unless {
        /// What is needed when the condition does not hold.
        then: Box<DepExpr>,
        /// Whether the named packages are installed or being installed.
        condition: Box<DepExpr>,
        /// What is needed when it holds.
        otherwise: Option<Box<DepExpr>>
    }
}

impl DepExpr {
    /// Every plain dependency string in the expression, conditions
    /// included, in the order written.
    pub fn terms(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.collect_terms(&mut out);
        out
    }

    /// Appends the expression's terms to `out` (see [`Self::terms`]).
    fn collect_terms<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            DepExpr::Term(term) => out.push(term),
            DepExpr::Or(items) | DepExpr::And(items) | DepExpr::With(items) => {
                for item in items {
                    item.collect_terms(out);
                }
            }
            DepExpr::If {
                then,
                condition,
                otherwise
            }
            | DepExpr::Unless {
                then,
                condition,
                otherwise
            } => {
                then.collect_terms(out);
                condition.collect_terms(out);
                if let Some(otherwise) = otherwise {
                    otherwise.collect_terms(out);
                }
            }
        }
    }
}

impl std::fmt::Display for DepExpr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        /// Writes `items` joined by ` op `, in parentheses.
        fn join(
            f: &mut std::fmt::Formatter<'_>,
            items: &[DepExpr],
            op: &str
        ) -> std::fmt::Result {
            write!(f, "(")?;
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    write!(f, " {op} ")?;
                }
                write!(f, "{item}")?;
            }
            write!(f, ")")
        }
        match self {
            DepExpr::Term(term) => write!(f, "{term}"),
            DepExpr::Or(items) => join(f, items, "or"),
            DepExpr::And(items) => join(f, items, "and"),
            DepExpr::With(items) => join(f, items, "with"),
            DepExpr::If {
                then,
                condition,
                otherwise
            } => {
                write!(f, "({then} if {condition}")?;
                if let Some(otherwise) = otherwise {
                    write!(f, " else {otherwise}")?;
                }
                write!(f, ")")
            }
            DepExpr::Unless {
                then,
                condition,
                otherwise
            } => {
                write!(f, "({then} unless {condition}")?;
                if let Some(otherwise) = otherwise {
                    write!(f, " else {otherwise}")?;
                }
                write!(f, ")")
            }
        }
    }
}

/// A parsed boolean dependency: its expression and the description after
/// the closing parenthesis (`(a or b):TLS backend`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RichDependency {
    /// The expression.
    pub expr: DepExpr,
    /// The description, if one follows the expression.
    pub description: Option<String>
}

/// Whether `dep_str` is a boolean dependency (it starts with `(`) rather
/// than a plain `manager:package[@version][:description]` string.
#[must_use]
pub fn is_rich_dependency(dep_str: &str) -> bool {
    dep_str.trim_start().starts_with('(')
}

/// One token of a boolean dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    /// `(`.
    Open,
    /// `)`.
    Close,
    /// `and`, `or`, `with`, `if`, `unless` or `else`.
    Keyword(&'static str),
    /// A plain dependency string.
    Term(String)
}

/// The operators of a boolean dependency.
const KEYWORDS: [&str; 6] = ["and", "or", "with", "if", "unless", "else"];

/// Splits the inside of a boolean dependency into tokens. Keywords are
/// whole words between spaces; consecutive other words form one term, so a
/// version range with spaces (`@>=1.0, <2.0`) stays whole.
fn tokenize(text: &str) -> Vec<Token> {
    /// Moves the words gathered in `words` into `tokens`, as keywords and
    /// terms.
    fn flush(words: &mut String, tokens: &mut Vec<Token>) {
        let mut term: Vec<&str> = Vec::new();
        for word in words.split_whitespace() {
            if let Some(keyword) = KEYWORDS.iter().find(|k| **k == word) {
                if !term.is_empty() {
                    tokens.push(Token::Term(term.join(" ")));
                    term.clear();
                }
                tokens.push(Token::Keyword(keyword));
            } else {
                term.push(word);
            }
        }
        if !term.is_empty() {
            tokens.push(Token::Term(term.join(" ")));
        }
        words.clear();
    }
    let mut tokens = Vec::new();
    let mut words = String::new();
    for c in text.chars() {
        match c {
            '(' | ')' => {
                flush(&mut words, &mut tokens);
                tokens.push(if c == '(' { Token::Open } else { Token::Close });
            }
            _ => words.push(c)
        }
    }
    flush(&mut words, &mut tokens);
    tokens
}

/// A recursive-descent reader over the tokens of a boolean dependency.
struct RichParser {
    /// The tokens.
    tokens: Vec<Token>,
    /// The next token to read.
    pos: usize
}

impl RichParser {
    /// The next token, without consuming it.
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    /// Consumes and returns the next token.
    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.pos).cloned();
        self.pos += 1;
        token
    }

    /// One operand: a term, or a parenthesized expression.
    fn operand(&mut self) -> Result<DepExpr> {
        match self.next() {
            Some(Token::Term(term)) => Ok(DepExpr::Term(term)),
            Some(Token::Open) => {
                let expr = self.expression()?;
                match self.next() {
                    Some(Token::Close) => Ok(expr),
                    _ => Err(anyhow!("missing ')'"))
                }
            }
            Some(Token::Keyword(k)) => {
                Err(anyhow!("'{k}' where a package was expected"))
            }
            Some(Token::Close) => {
                Err(anyhow!("')' where a package was expected"))
            }
            None => Err(anyhow!("a package is missing at the end"))
        }
    }

    /// The inside of a pair of parentheses: operands joined by one kind of
    /// operator, like RPM (`a or b or c`; mixing needs parentheses), or
    /// `a if b [else c]` / `a unless b [else c]`.
    fn expression(&mut self) -> Result<DepExpr> {
        let first = self.operand()?;
        let Some(Token::Keyword(op)) = self.peek().cloned() else {
            return Ok(first);
        };
        self.pos += 1;
        match op {
            "if" | "unless" => {
                let condition = Box::new(self.operand()?);
                let otherwise = if self.peek() == Some(&Token::Keyword("else"))
                {
                    self.pos += 1;
                    Some(Box::new(self.operand()?))
                } else {
                    None
                };
                if let Some(Token::Keyword(k)) = self.peek() {
                    return Err(anyhow!(
                        "'{k}' after '{op}' needs parentheses around one side"
                    ));
                }
                let then = Box::new(first);
                Ok(if op == "if" {
                    DepExpr::If {
                        then,
                        condition,
                        otherwise
                    }
                } else {
                    DepExpr::Unless {
                        then,
                        condition,
                        otherwise
                    }
                })
            }
            "else" => Err(anyhow!("'else' without 'if' or 'unless'")),
            _ => {
                let mut items = vec![first, self.operand()?];
                while let Some(Token::Keyword(next)) = self.peek().cloned() {
                    if next != op {
                        return Err(anyhow!(
                            "'{op}' and '{next}' mixed without parentheses"
                        ));
                    }
                    self.pos += 1;
                    items.push(self.operand()?);
                }
                Ok(match op {
                    "or" => DepExpr::Or(items),
                    "and" => DepExpr::And(items),
                    _ => DepExpr::With(items)
                })
            }
        }
    }
}

/// Parses a boolean dependency: `(expression)` with an optional
/// `:description` after the closing parenthesis. Terms are not checked
/// here; [`parse_dependency_string`] reads each.
///
/// # Errors
///
/// Returns an error if the string is not a well-formed expression.
pub fn parse_rich_dependency(dep_str: &str) -> Result<RichDependency> {
    let text = dep_str.trim();
    if !text.starts_with('(') {
        return Err(anyhow!("'{dep_str}' is not a boolean dependency"));
    }
    // The closing parenthesis that matches the first one.
    let mut depth = 0usize;
    let mut end = None;
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| anyhow!("unbalanced ')' in '{dep_str}'"))?;
                if depth == 0 {
                    end = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let end = end.ok_or_else(|| anyhow!("missing ')' in '{dep_str}'"))?;
    let inner = text.get(..=end).unwrap_or(text);
    let rest = text.get(end + 1..).unwrap_or("").trim();
    let description = if rest.is_empty() {
        None
    } else if let Some(desc) = rest.strip_prefix(':') {
        Some(desc.trim().to_string()).filter(|d| !d.is_empty())
    } else {
        return Err(anyhow!(
            "unexpected '{rest}' after the expression in '{dep_str}' (a \
             description follows a ':')"
        ));
    };
    let mut parser = RichParser {
        tokens: tokenize(inner),
        pos: 0
    };
    let expr = parser
        .operand()
        .map_err(|e| anyhow!("invalid boolean dependency '{dep_str}': {e}"))?;
    if parser.peek().is_some() {
        return Err(anyhow!(
            "invalid boolean dependency '{dep_str}': unexpected text after \
             the expression"
        ));
    }
    Ok(RichDependency { expr, description })
}
