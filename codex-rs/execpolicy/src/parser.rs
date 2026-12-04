mod syntax;

use codex_utils_absolute_path::AbsolutePathBuf;
use multimap::MultiMap;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use crate::Decision;
use crate::rule::NetworkRule;
use crate::rule::NetworkRuleProtocol;
use crate::rule::PatternToken;
use crate::rule::PrefixPattern;
use crate::rule::PrefixRule;
use crate::rule::RuleRef;
use crate::rule::validate_match_examples;
use crate::rule::validate_not_match_examples;
use codex_execpolicy_rules::Error;
use codex_execpolicy_rules::ErrorLocation;
use codex_execpolicy_rules::Result;
use codex_execpolicy_rules::executable_lookup_key;
use codex_execpolicy_rules::executable_path_lookup_key;

use syntax::Arguments;
use syntax::Call;
use syntax::Function;
use syntax::Literal;
use syntax::Reader;

#[derive(Default)]
pub struct PolicyParser {
    rules_by_program: MultiMap<String, RuleRef>,
    network_rules: Vec<NetworkRule>,
    host_executables_by_name: HashMap<String, Arc<[AbsolutePathBuf]>>,
}

impl PolicyParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds one file only after all declarations and their examples pass validation.
    pub fn parse(
        &mut self,
        policy_identifier: &str,
        policy_file_contents: &str,
    ) -> crate::Result<()> {
        let mut reader = Reader::new(policy_identifier, policy_file_contents);
        let mut pending = Vec::new();
        let mut networks = Vec::new();
        let mut hosts = self.host_executables_by_name.clone();

        while let Some(Call {
            function,
            mut args,
            location,
        }) = reader.next_call()?
        {
            let result = match function {
                Function::PrefixRule => {
                    prefix_rule(&mut args, &location).map(|rule| pending.push(rule))
                }
                Function::NetworkRule => network_rule(&mut args).map(|rule| networks.push(rule)),
                Function::HostExecutable => host_executable(&mut args).map(|(name, paths)| {
                    hosts.insert(name, paths);
                }),
            };
            result.map_err(|error| crate::Error::Parse {
                location,
                message: error.to_string(),
            })?;
        }

        // Examples can depend on host declarations later in the same file.
        for prefix in &pending {
            if prefix.matches.is_empty() && prefix.not_matches.is_empty() {
                continue;
            }
            let rules = prefix
                .rules
                .iter()
                .map(|rule| (rule.program().to_owned(), rule.clone()))
                .collect();
            let policy = crate::Policy::from_parts(rules, Vec::new(), hosts.clone());
            validate_not_match_examples(&policy, &prefix.rules, &prefix.not_matches)
                .and_then(|()| validate_match_examples(&policy, &prefix.rules, &prefix.matches))
                .map_err(|error| error.with_location(prefix.location.clone()))?;
        }

        self.host_executables_by_name = hosts;
        self.network_rules.extend(networks);
        for prefix in pending {
            for rule in prefix.rules {
                self.rules_by_program
                    .insert(rule.program().to_owned(), rule);
            }
        }
        Ok(())
    }

    pub fn build(self) -> crate::Policy {
        crate::Policy::from_parts(
            self.rules_by_program,
            self.network_rules,
            self.host_executables_by_name,
        )
    }
}

struct PendingPrefix {
    rules: Vec<RuleRef>,
    matches: Vec<Vec<String>>,
    not_matches: Vec<Vec<String>>,
    location: ErrorLocation,
}

fn required(args: &mut Arguments, name: &str) -> Result<Literal> {
    args.remove(name)
        .ok_or_else(|| Error::InvalidRule(format!("missing argument {name}")))
}

impl Literal {
    fn string(self) -> Result<String> {
        match self {
            Self::String(raw) => Ok(raw),
            Self::List(_) | Self::Bool(_) => Err(Error::InvalidRule("expected a string".into())),
        }
    }

    fn list(self) -> Result<Vec<Self>> {
        match self {
            Self::List(items) => Ok(items),
            Self::String(_) | Self::Bool(_) => Err(Error::InvalidRule("expected a list".into())),
        }
    }
}

fn justification(args: &mut Arguments) -> Result<Option<String>> {
    let value = args
        .remove("justification")
        .map(Literal::string)
        .transpose()?;
    if value.as_ref().is_some_and(|s| s.trim().is_empty()) {
        return Err(Error::InvalidRule("justification cannot be empty".into()));
    }
    Ok(value)
}

fn prefix_rule(args: &mut Arguments, location: &ErrorLocation) -> Result<PendingPrefix> {
    let pattern = required(args, "pattern")?
        .list()?
        .into_iter()
        .map(|value| match value {
            Literal::String(raw) => Ok(PatternToken::Single(raw)),
            Literal::List(items) => {
                let alternatives = items
                    .into_iter()
                    .map(Literal::string)
                    .collect::<Result<Vec<_>>>()?;
                match alternatives.as_slice() {
                    [] => Err(Error::InvalidPattern(
                        "pattern alternatives cannot be empty".into(),
                    )),
                    [single] => Ok(PatternToken::Single(single.clone())),
                    _ => Ok(PatternToken::Alts(alternatives)),
                }
            }
            Literal::Bool(_) => Err(Error::InvalidPattern(
                "expected string or list of strings".into(),
            )),
        })
        .collect::<Result<Vec<_>>>()?;
    let (head, rest) = pattern
        .split_first()
        .ok_or_else(|| Error::InvalidPattern("pattern cannot be empty".into()))?;
    let rest: Arc<[PatternToken]> = Arc::from(rest);
    let canonical_matching = match args.remove("canonical_matching") {
        None => false,
        Some(Literal::Bool(value)) => value,
        Some(_) => {
            return Err(Error::InvalidRule(
                "canonical_matching must be a boolean".into(),
            ));
        }
    };
    let decision = match args.remove("decision") {
        Some(value) => Decision::parse(&value.string()?)?,
        None => Decision::Allow,
    };
    let justification = justification(args)?;
    let rules = head
        .alternatives()
        .iter()
        .map(|head| {
            Arc::new(PrefixRule {
                pattern: PrefixPattern {
                    canonical_matching,
                    first: Arc::from(head.as_str()),
                    rest: rest.clone(),
                },
                decision,
                justification: justification.clone(),
            }) as RuleRef
        })
        .collect();
    Ok(PendingPrefix {
        rules,
        matches: examples(args.remove("match"))?,
        not_matches: examples(args.remove("not_match"))?,
        location: location.clone(),
    })
}

fn examples(value: Option<Literal>) -> Result<Vec<Vec<String>>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    value
        .list()?
        .into_iter()
        .map(|value| {
            let tokens = match value {
                Literal::String(raw) => shlex::split(&raw).ok_or_else(|| {
                    Error::InvalidExample("example string has invalid shell syntax".into())
                })?,
                Literal::List(items) => items
                    .into_iter()
                    .map(Literal::string)
                    .collect::<Result<_>>()?,
                Literal::Bool(_) => {
                    return Err(Error::InvalidExample("expected a string or list".into()));
                }
            };
            if tokens.is_empty() {
                Err(Error::InvalidExample("example cannot be empty".into()))
            } else {
                Ok(tokens)
            }
        })
        .collect()
}

fn network_rule(args: &mut Arguments) -> Result<NetworkRule> {
    let host = crate::rule::normalize_network_rule_host(&required(args, "host")?.string()?)?;
    let protocol = NetworkRuleProtocol::parse(&required(args, "protocol")?.string()?)?;
    let decision = match required(args, "decision")?.string()?.as_str() {
        "deny" => Decision::Forbidden,
        raw => Decision::parse(raw)?,
    };
    Ok(NetworkRule {
        host,
        protocol,
        decision,
        justification: justification(args)?,
    })
}

fn host_executable(args: &mut Arguments) -> Result<(String, Arc<[AbsolutePathBuf]>)> {
    let name = required(args, "name")?.string()?;
    validate_host_executable_name(&name)?;
    let key = executable_lookup_key(&name);
    let mut paths = Vec::new();
    for value in required(args, "paths")?.list()? {
        let raw = value.string()?;
        let path = parse_literal_absolute_path(&raw)?;
        if executable_path_lookup_key(path.as_path()).as_ref() != Some(&key) {
            return Err(Error::InvalidRule(format!(
                "host_executable path {raw:?} must have basename `{name}`"
            )));
        }
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    Ok((key, paths.into()))
}

fn parse_literal_absolute_path(raw: &str) -> Result<AbsolutePathBuf> {
    if !Path::new(raw).is_absolute() {
        return Err(Error::InvalidRule(format!(
            "host_executable paths must be absolute (got {raw})"
        )));
    }

    AbsolutePathBuf::try_from(raw.to_string())
        .map_err(|error| Error::InvalidRule(format!("invalid absolute path `{raw}`: {error}")))
}

fn validate_host_executable_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::InvalidRule(
            "host_executable name cannot be empty".to_string(),
        ));
    }

    let path = Path::new(name);
    if path.components().count() != 1
        || path.file_name().and_then(|value| value.to_str()) != Some(name)
    {
        return Err(Error::InvalidRule(format!(
            "host_executable name must be a bare executable name (got {name})"
        )));
    }

    Ok(())
}
