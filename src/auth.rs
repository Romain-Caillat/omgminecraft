//! Qui a le droit d'ouvrir le panel.
//!
//! Deux modes, choisis au démarrage (`OMG_AUTH`) :
//!
//! - **`nb-gate`** : le panel n'écoute qu'en local, derrière un Caddy qui fait
//!   le `forward_auth` vers nb-gate. Caddy pose `X-NB-User`, `X-NB-Name` et
//!   `X-NB-Groups` en écrasant ce qu'envoie le client ; on les croit, et
//!   l'accès dépend des groupes NetBird de la personne.
//! - **`cidr`** (repli) : pas d'identité, seule l'IP source compte
//!   (`OMG_ALLOWED_CIDRS`, NetBird + boucle locale par défaut).
//!
//! Les en-têtes ne valent quelque chose que si personne ne peut joindre le
//! panel sans passer par Caddy : le mode `nb-gate` refuse donc de démarrer si
//! `OMG_LISTEN` n'est pas une adresse de boucle locale.

use std::net::{IpAddr, SocketAddr};

use anyhow::{bail, Result};
use axum::http::HeaderMap;
use ipnet::IpNet;
use serde::Serialize;

pub enum AuthMode {
    NbGate { groups: Vec<String> },
    Cidr { allowed: Vec<IpNet> },
}

impl AuthMode {
    /// `mode` vide = automatique : `nb-gate` si l'écoute est locale, `cidr` sinon.
    pub fn new(mode: &str, listen: SocketAddr, groups: Vec<String>, allowed: Vec<IpNet>) -> Result<Self> {
        let local = listen.ip().is_loopback();
        match mode.trim() {
            "" | "auto" if local => Ok(Self::NbGate { groups }),
            "" | "auto" => Ok(Self::Cidr { allowed }),
            "nb-gate" if local => Ok(Self::NbGate { groups }),
            "nb-gate" => bail!(
                "OMG_AUTH=nb-gate exige OMG_LISTEN en boucle locale (127.0.0.1:…), pas {listen} : \
                 sinon n'importe qui contourne Caddy et forge X-NB-User"
            ),
            "cidr" => Ok(Self::Cidr { allowed }),
            other => bail!("OMG_AUTH : « {other} » inconnu (nb-gate, cidr ou auto)"),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Self::NbGate { groups } => format!("nb-gate (groupes : {})", groups.join(", ")),
            Self::Cidr { allowed } => {
                let nets: Vec<_> = allowed.iter().map(ToString::to_string).collect();
                format!("cidr ({})", nets.join(", "))
            }
        }
    }
}

/// La personne connectée, telle que nb-gate l'a décrite.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct NbUser {
    pub email: String,
    pub name: String,
    pub groups: Vec<String>,
}

/// Décide pour une requête. `Ok(None)` : autorisée sans identité (mode cidr).
pub fn check(mode: &AuthMode, headers: &HeaderMap, peer: SocketAddr) -> Result<Option<NbUser>, String> {
    match mode {
        AuthMode::Cidr { allowed } => {
            let ip = match peer.ip() {
                IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
                ip => ip,
            };
            if allowed.iter().any(|n| n.contains(&ip)) {
                Ok(None)
            } else {
                Err(format!("{ip} hors des réseaux autorisés"))
            }
        }
        AuthMode::NbGate { groups } => {
            let user = from_headers(headers).ok_or("identité NetBird absente")?;
            if user.groups.iter().any(|g| groups.contains(g)) {
                Ok(Some(user))
            } else {
                Err(format!("{} n'est dans aucun groupe autorisé", user.email))
            }
        }
    }
}

fn from_headers(h: &HeaderMap) -> Option<NbUser> {
    let get = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).map(str::trim).unwrap_or("");
    let email = get("x-nb-user");
    if email.is_empty() {
        return None;
    }
    let name = percent_decode(get("x-nb-name"));
    Some(NbUser {
        email: email.to_string(),
        name: if name.trim().is_empty() { email.to_string() } else { name },
        groups: get("x-nb-groups")
            .split(',')
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .map(String::from)
            .collect(),
    })
}

/// `Ren%C3%A9` → `René`. Une séquence invalide est gardée telle quelle.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok();
            if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    fn gate() -> AuthMode {
        AuthMode::new("", addr("127.0.0.1:8080"), vec!["admin".into(), "team-minecraft-admin".into()], vec![])
            .unwrap()
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, v.parse().unwrap());
        }
        h
    }

    const PEER: &str = "127.0.0.1:50000";

    #[test]
    fn mode_suit_l_adresse_d_ecoute() {
        assert!(matches!(gate(), AuthMode::NbGate { .. }));
        assert!(matches!(
            AuthMode::new("", addr("0.0.0.0:8080"), vec![], vec![]).unwrap(),
            AuthMode::Cidr { .. }
        ));
        assert!(matches!(
            AuthMode::new("cidr", addr("127.0.0.1:8080"), vec![], vec![]).unwrap(),
            AuthMode::Cidr { .. }
        ));
        assert!(AuthMode::new("nb-gate", addr("0.0.0.0:8080"), vec![], vec![]).is_err());
        assert!(AuthMode::new("nb-gate", addr("[::1]:8080"), vec![], vec![]).is_ok());
        assert!(AuthMode::new("bidon", addr("127.0.0.1:8080"), vec![], vec![]).is_err());
    }

    #[test]
    fn admin_entre_avec_son_identite() {
        let h = headers(&[
            ("x-nb-user", "rene@example.org"),
            ("x-nb-name", "Ren%C3%A9%20C."),
            ("x-nb-groups", "team-game, admin"),
        ]);
        let u = check(&gate(), &h, addr(PEER)).unwrap().unwrap();
        assert_eq!(u.email, "rene@example.org");
        assert_eq!(u.name, "René C.");
        assert_eq!(u.groups, vec!["team-game", "admin"]);
    }

    #[test]
    fn groupe_dedie_suffit() {
        let h = headers(&[("x-nb-user", "a@b.c"), ("x-nb-groups", "team-minecraft-admin")]);
        let u = check(&gate(), &h, addr(PEER)).unwrap().unwrap();
        assert_eq!(u.name, "a@b.c", "sans nom, on affiche l'email");
    }

    #[test]
    fn hors_des_groupes_refuse() {
        let h = headers(&[("x-nb-user", "a@b.c"), ("x-nb-groups", "team-game,team-media")]);
        assert!(check(&gate(), &h, addr(PEER)).is_err());
        // Pas de correspondance partielle.
        let h = headers(&[("x-nb-user", "a@b.c"), ("x-nb-groups", "admins,team-minecraft")]);
        assert!(check(&gate(), &h, addr(PEER)).is_err());
    }

    #[test]
    fn sans_en_tetes_refuse_meme_en_local() {
        assert!(check(&gate(), &HeaderMap::new(), addr(PEER)).is_err());
        let h = headers(&[("x-nb-user", ""), ("x-nb-groups", "admin")]);
        assert!(check(&gate(), &h, addr(PEER)).is_err());
    }

    #[test]
    fn mode_cidr_inchange() {
        let m = AuthMode::new(
            "cidr",
            addr("0.0.0.0:8080"),
            vec![],
            vec!["100.64.0.0/10".parse().unwrap(), "127.0.0.0/8".parse().unwrap()],
        )
        .unwrap();
        assert_eq!(check(&m, &HeaderMap::new(), addr("100.100.1.2:1")), Ok(None));
        assert_eq!(check(&m, &HeaderMap::new(), addr("[::ffff:127.0.0.1]:1")), Ok(None));
        assert!(check(&m, &HeaderMap::new(), addr("192.168.1.10:1")).is_err());
        // Les en-têtes ne donnent rien en mode cidr.
        let h = headers(&[("x-nb-user", "a@b.c"), ("x-nb-groups", "admin")]);
        assert!(check(&m, &h, addr("192.168.1.10:1")).is_err());
    }

    #[test]
    fn decodage_pourcentage() {
        assert_eq!(percent_decode("Ren%C3%A9"), "René");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("a%zzb"), "a%zzb");
        assert_eq!(percent_decode("%4"), "%4");
    }
}
