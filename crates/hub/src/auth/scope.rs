//! API token scopes. `admin` implies every other scope.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    ReadMetrics,
    ReadLogs,
    ReadIntegrations,
    Admin,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::ReadMetrics => "read:metrics",
            Scope::ReadLogs => "read:logs",
            Scope::ReadIntegrations => "read:integrations",
            Scope::Admin => "admin",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct UnknownScope;

impl fmt::Display for UnknownScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unknown scope")
    }
}

impl std::error::Error for UnknownScope {}

impl FromStr for Scope {
    type Err = UnknownScope;

    fn from_str(s: &str) -> Result<Self, UnknownScope> {
        match s {
            "read:metrics" => Ok(Scope::ReadMetrics),
            "read:logs" => Ok(Scope::ReadLogs),
            "read:integrations" => Ok(Scope::ReadIntegrations),
            "admin" => Ok(Scope::Admin),
            _ => Err(UnknownScope),
        }
    }
}

impl Serialize for Scope {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Scope {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// True if `granted` covers `needed` (`Admin` covers all).
pub fn allows(granted: &[Scope], needed: Scope) -> bool {
    granted.iter().any(|&g| g == Scope::Admin || g == needed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_roundtrip_all() {
        for (s, v) in [
            ("read:metrics", Scope::ReadMetrics),
            ("read:logs", Scope::ReadLogs),
            ("read:integrations", Scope::ReadIntegrations),
            ("admin", Scope::Admin),
        ] {
            assert_eq!(s.parse::<Scope>().unwrap(), v);
            assert_eq!(v.as_str(), s);
            assert_eq!(serde_json::to_string(&v).unwrap(), format!("\"{s}\""));
            assert_eq!(
                serde_json::from_str::<Scope>(&format!("\"{s}\"")).unwrap(),
                v
            );
        }
    }

    #[test]
    fn rejects_unknown() {
        assert!("read:everything".parse::<Scope>().is_err());
        assert!(serde_json::from_str::<Scope>("\"read:everything\"").is_err());
    }

    #[test]
    fn admin_implies_all() {
        assert!(allows(&[Scope::Admin], Scope::ReadLogs));
        assert!(!allows(&[Scope::ReadMetrics], Scope::ReadLogs));
        assert!(allows(
            &[Scope::ReadMetrics, Scope::ReadLogs],
            Scope::ReadLogs
        ));
        assert!(!allows(&[], Scope::ReadLogs));
    }
}
