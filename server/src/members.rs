//! Member sign-in through a TACHYON end-user directory (OAuth code + PKCE).
//! The browser only holds this server's own session cookie, never a token.
use crate::http::*;
use rsa::{BigUint, Pkcs1v15Sign, RsaPublicKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use worker::*;

const SESSION_COOKIE: &str = "__Host-manga-session";
/// `{state}.{verifier}.{return path}` of the sign-in this browser started.
const SIGN_IN_COOKIE: &str = "__Host-manga-sign-in";
const SIGN_IN_SECONDS: i64 = 15 * 60;
/// As long as a session at TACHYON, which a refresh does not extend.
const SESSION_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const REFRESH_EARLY_MS: i64 = 30_000;
const REFRESH_LOCK_MS: i64 = 30_000;
/// How long a reader stays signed in while TACHYON cannot be asked.
const OUTAGE_MS: i64 = 24 * 60 * 60 * 1000;

pub struct Members {
    /// `https://host`, where browsers reach this server.
    pub origin: String,
    issuer: String,
    client_id: String,
    client_secret: String,
}
#[derive(Debug, PartialEq)]
struct Verified {
    member_id: String,
    expires_at: i64,
}
struct Tokens {
    verified: Verified,
    refresh_token: String,
}
enum Refusal {
    /// TACHYON ended the session.
    Ended,
    /// An outage or a wrong setting: the session is kept. Holds the new refresh
    /// token when only the check of the answer failed.
    Unavailable(Option<String>),
}
#[derive(Deserialize)]
struct Jwk {
    kid: Option<String>,
    n: Option<String>,
    e: Option<String>,
}
#[derive(Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}
#[derive(Deserialize)]
struct SessionRow {
    member_id: String,
    refresh_token: String,
    access_expires_at: i64,
    ends_at: i64,
}

fn form(fields: &[(&str, &str)]) -> String {
    let encode = |v: &str| String::from(js_sys::encode_uri_component(v));
    fields
        .iter()
        .map(|(k, v)| format!("{k}={}", encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Only a path of this site, so that a crafted link cannot send readers away.
fn local_path(path: &str) -> &str {
    let safe = path.starts_with('/')
        && !path.starts_with("//")
        && path.len() <= 300
        && path
            .bytes()
            .all(|c| c.is_ascii_graphic() && !matches!(c, b'\\' | b'"' | b'<' | b'>'));
    if safe { path } else { "/" }
}

/// One key signs for every directory: `iss` and `aud` tie a token to this app.
fn verify(
    token: &str,
    keys: &[Jwk],
    issuer: &str,
    client_id: &str,
    now: i64,
) -> std::result::Result<Verified, Refusal> {
    let parts: Vec<_> = token.split('.').collect();
    let [head, payload, signature] = parts[..] else {
        return Err(Refusal::Ended);
    };
    let decode = |part: &str| -> Option<serde_json::Value> {
        serde_json::from_slice(&from_base64url(part)?).ok()
    };
    let (Some(header), Some(claims), Some(signature)) =
        (decode(head), decode(payload), from_base64url(signature))
    else {
        return Err(Refusal::Ended);
    };
    if header["alg"] != "RS256" || header["typ"] != "at+jwt" {
        return Err(Refusal::Ended);
    }
    // While the signing key is replaced, the list may lack the new one.
    let key = keys
        .iter()
        .find(|k| k.kid.is_some() && k.kid.as_deref() == header["kid"].as_str())
        .and_then(|k| {
            let part =
                |v: &Option<String>| Some(BigUint::from_bytes_be(&from_base64url(v.as_deref()?)?));
            RsaPublicKey::new(part(&k.n)?, part(&k.e)?).ok()
        })
        .ok_or(Refusal::Unavailable(None))?;
    let digest = Sha256::digest(format!("{head}.{payload}").as_bytes());
    key.verify(Pkcs1v15Sign::new::<Sha256>(), &digest, &signature)
        .map_err(|_| Refusal::Ended)?;
    let member_id = claims["sub"].as_str().unwrap_or_default();
    let expires_at = claims["exp"].as_i64().unwrap_or_default() * 1000;
    let is_member = member_id.strip_prefix("eu_").is_some_and(|id| {
        !id.is_empty()
            && id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    });
    if claims["iss"] != issuer
        || claims["aud"] != client_id
        || claims["client_id"] != client_id
        || !is_member
        || expires_at + 60_000 <= now
    {
        return Err(Refusal::Ended);
    }
    Ok(Verified {
        member_id: member_id.into(),
        expires_at,
    })
}

impl Members {
    /// None until every setting is present: the site then works without sign-in.
    pub fn from_env(env: &Env) -> Option<Self> {
        Some(Self {
            origin: setting(env, "APP_ORIGIN")?,
            issuer: setting(env, "MEMBER_ISSUER")?,
            client_id: setting(env, "MEMBER_CLIENT_ID")?,
            client_secret: setting(env, "MEMBER_CLIENT_SECRET")?,
        })
    }
    fn callback_url(&self) -> String {
        format!("{}/callback", self.origin)
    }
    /// A change must come from a page of this site.
    pub fn same_origin(&self, req: &Request) -> Result<bool> {
        Ok(req.headers().get("Origin")?.as_deref() == Some(&self.origin))
    }

    pub fn sign_in(&self, req: &Request) -> Result<Response> {
        let url = req.url()?;
        let back = url
            .query_pairs()
            .find(|(k, _)| k == "return")
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default();
        let (state, verifier) = (random_token()?, random_token()?);
        let query = form(&[
            ("response_type", "code"),
            ("client_id", &self.client_id),
            ("redirect_uri", &self.callback_url()),
            ("scope", "openid email"),
            ("state", &state),
            ("code_challenge", &sha256(&verifier)),
            ("code_challenge_method", "S256"),
        ]);
        let back = base64url(local_path(&back).as_bytes());
        redirect(
            &format!("{}/oauth2/authorize?{query}", self.issuer),
            &[set_cookie(
                SIGN_IN_COOKIE,
                &format!("{state}.{verifier}.{back}"),
                SIGN_IN_SECONDS,
            )],
        )
    }

    /// Where a member leaves or signs out of every device.
    pub fn account(&self) -> Result<Response> {
        let query = form(&[
            ("client_id", &self.client_id),
            ("redirect_uri", &self.callback_url()),
        ]);
        redirect(&format!("{}/account?{query}", self.issuer), &[])
    }

    pub async fn callback(&self, req: &Request, db: &D1Database) -> Result<Response> {
        let url = req.url()?;
        let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        let get = |name: &str| query.get(name).map(String::as_str);
        if get("account") == Some("done") {
            // Anyone can make this URL and it proves nothing, so ask TACHYON.
            if let Some(member) = self.recheck(req, db).await? {
                self.erase_withdrawn(db, &[member]).await?;
            }
            return redirect("/", &[]);
        }
        let started = cookie(req, SIGN_IN_COOKIE)?.unwrap_or_default();
        let parts: Vec<_> = started.split('.').collect();
        let failed = || redirect("/?sign-in=failed", &[set_cookie(SIGN_IN_COOKIE, "", 0)]);
        let [state, verifier, back] = parts[..] else {
            return failed();
        };
        // `iss` keeps an answer of another directory out.
        if get("state") != Some(state) || get("iss") != Some(&self.issuer) {
            return failed();
        }
        let Some(code) = get("code") else {
            return failed();
        };
        let Ok(tokens) = self
            .tokens(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", &self.callback_url()),
                ("code_verifier", verifier),
            ])
            .await
        else {
            return failed();
        };
        // Always a new ID, so that a planted cookie never becomes a session.
        let id = random_token()?;
        db.prepare("INSERT INTO sessions (id_hash, member_id, refresh_token, access_expires_at, ends_at) VALUES (?, ?, ?, ?, ?)")
            .bind(&[
                sha256(&id).into(),
                tokens.verified.member_id.into(),
                tokens.refresh_token.into(),
                num(tokens.verified.expires_at),
                num(now() + SESSION_MS),
            ])?
            .run()
            .await?;
        self.end(req, db).await?;
        let back = from_base64url(back)
            .and_then(|b| String::from_utf8(b).ok())
            .unwrap_or_default();
        redirect(
            local_path(&back),
            &[
                set_cookie(SESSION_COOKIE, &id, SESSION_MS / 1000),
                set_cookie(SIGN_IN_COOKIE, "", 0),
            ],
        )
    }

    pub async fn sign_out(&self, req: &Request, db: &D1Database) -> Result<Response> {
        self.end(req, db).await?;
        redirect("/", &[set_cookie(SESSION_COOKIE, "", 0)])
    }

    /// Ends this browser's session here first, then at TACHYON.
    async fn end(&self, req: &Request, db: &D1Database) -> Result<()> {
        let Some(id) = cookie(req, SESSION_COOKIE)? else {
            return Ok(());
        };
        let Some(token) = db
            .prepare("DELETE FROM sessions WHERE id_hash = ? RETURNING refresh_token")
            .bind(&[sha256(&id).into()])?
            .first::<String>(Some("refresh_token"))
            .await?
        else {
            return Ok(());
        };
        if self
            .post("oauth2/revoke", &[("token", &token)])
            .await
            .is_err()
        {
            console_error!("revoke did not reach TACHYON");
        }
        Ok(())
    }

    /// The signed-in member, if any.
    pub async fn member(&self, req: &Request, db: &D1Database) -> Result<Option<String>> {
        self.open(req, db, false).await
    }

    /// Asks TACHYON now. Answers whose session it is, also when it just ended.
    async fn recheck(&self, req: &Request, db: &D1Database) -> Result<Option<String>> {
        let Some(id) = cookie(req, SESSION_COOKIE)? else {
            return Ok(None);
        };
        let member = self.row(db, &sha256(&id)).await?.map(|row| row.member_id);
        self.open(req, db, true).await?;
        Ok(member)
    }

    async fn row(&self, db: &D1Database, hash: &str) -> Result<Option<SessionRow>> {
        db.prepare("SELECT member_id, refresh_token, access_expires_at, ends_at FROM sessions WHERE id_hash = ?")
            .bind(&[hash.into()])?
            .first::<SessionRow>(None)
            .await
    }

    async fn open(&self, req: &Request, db: &D1Database, force: bool) -> Result<Option<String>> {
        let Some(id) = cookie(req, SESSION_COOKIE)? else {
            return Ok(None);
        };
        let hash = sha256(&id);
        let Some(row) = self.row(db, &hash).await? else {
            return Ok(None);
        };
        let now = now();
        if now >= row.ends_at {
            return self.forget(db, &hash).await;
        }
        if !force && now < row.access_expires_at - REFRESH_EARLY_MS {
            return Ok(Some(row.member_id));
        }
        let stale = now > row.access_expires_at + OUTAGE_MS;
        let locked = db
            .prepare("UPDATE sessions SET refresh_locked_until = ? WHERE id_hash = ? AND refresh_token = ? AND refresh_locked_until < ? RETURNING id_hash")
            .bind(&[
                num(now + REFRESH_LOCK_MS),
                hash.as_str().into(),
                row.refresh_token.as_str().into(),
                num(now),
            ])?
            .first::<String>(Some("id_hash"))
            .await?
            .is_some();
        if !locked {
            // Another request is asking right now, or TACHYON was just down.
            return Ok((!stale).then_some(row.member_id));
        }
        match self
            .tokens(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", &row.refresh_token),
            ])
            .await
        {
            Ok(tokens) if tokens.verified.member_id == row.member_id => {
                db.prepare("UPDATE sessions SET refresh_token = ?, access_expires_at = ?, refresh_locked_until = 0 WHERE id_hash = ?")
                    .bind(&[
                        tokens.refresh_token.into(),
                        num(tokens.verified.expires_at),
                        hash.as_str().into(),
                    ])?
                    .run()
                    .await?;
                Ok(Some(row.member_id))
            }
            Ok(_) | Err(Refusal::Ended) => self.forget(db, &hash).await,
            Err(Refusal::Unavailable(token)) => {
                if let Some(token) = token {
                    db.prepare("UPDATE sessions SET refresh_token = ? WHERE id_hash = ?")
                        .bind(&[token.into(), hash.as_str().into()])?
                        .run()
                        .await?;
                }
                Ok((!stale).then_some(row.member_id))
            }
        }
    }

    async fn forget(&self, db: &D1Database, hash: &str) -> Result<Option<String>> {
        db.prepare("DELETE FROM sessions WHERE id_hash = ?")
            .bind(&[hash.into()])?
            .run()
            .await?;
        Ok(None)
    }

    /// Erases members who left. Only TACHYON's explicit answer counts: an
    /// outage, a refusal or an unknown ID erases nothing.
    pub async fn erase_withdrawn(&self, db: &D1Database, members: &[String]) -> Result<usize> {
        #[derive(Deserialize)]
        struct Status {
            withdrawn: Vec<String>,
            unknown: Vec<String>,
        }
        let mut erased = 0;
        for some in members.chunks(100) {
            let mut response = self
                .post("members/status", &[("members", &some.join(" "))])
                .await?;
            if response.status_code() != 200 {
                return Err("members/status was refused".into());
            }
            let status: Status = response.json().await?;
            if !status.unknown.is_empty() {
                console_error!("TACHYON does not know {} members", status.unknown.len());
            }
            for member in status.withdrawn.iter().filter(|m| some.contains(m)) {
                db.batch(vec![
                    db.prepare("DELETE FROM sessions WHERE member_id = ?")
                        .bind(&[member.as_str().into()])?,
                    // The sale stays in the books, without whose it was.
                    db.prepare("UPDATE orders SET member_id = 'withdrawn:' || id, payment_form = NULL WHERE member_id = ?")
                        .bind(&[member.as_str().into()])?,
                ])
                .await?;
                erased += 1;
            }
        }
        Ok(erased)
    }

    /// Run daily: TACHYON does not announce withdrawals.
    pub async fn erase_all_withdrawn(&self, db: &D1Database) -> Result<usize> {
        #[derive(Deserialize)]
        struct Row {
            member_id: String,
        }
        let rows = db
            .prepare("SELECT member_id FROM sessions UNION SELECT member_id FROM orders WHERE member_id LIKE 'eu\\_%' ESCAPE '\\'")
            .all()
            .await?
            .results::<Row>()?;
        let members: Vec<_> = rows.into_iter().map(|row| row.member_id).collect();
        self.erase_withdrawn(db, &members).await
    }

    async fn post(&self, path: &str, fields: &[(&str, &str)]) -> Result<Response> {
        let mut fields = fields.to_vec();
        fields.push(("client_id", &self.client_id));
        fields.push(("client_secret", &self.client_secret));
        call(
            Method::Post,
            &format!("{}/{path}", self.issuer),
            &[("Content-Type", "application/x-www-form-urlencoded")],
            Some(form(&fields)),
        )
        .await
    }

    async fn keys(&self) -> Result<Vec<Jwk>> {
        let url = format!("{}/oauth2/jwks", self.issuer);
        let mut response = call(Method::Get, &url, &[], None).await?;
        if response.status_code() != 200 {
            return Err("jwks was refused".into());
        }
        Ok(response.json::<Jwks>().await?.keys)
    }

    async fn tokens(&self, fields: &[(&str, &str)]) -> std::result::Result<Tokens, Refusal> {
        #[derive(Deserialize)]
        struct Answer {
            access_token: Option<String>,
            refresh_token: Option<String>,
            error: Option<String>,
        }
        let down = |_| Refusal::Unavailable(None);
        // Before the token is spent: without the keys its answer is useless.
        let keys = self.keys().await.map_err(down)?;
        let mut response = self.post("oauth2/token", fields).await.map_err(down)?;
        let status = response.status_code();
        let answer: Answer = response.json().await.map_err(down)?;
        if status != 200 {
            console_error!("token was refused: {status} {:?}", answer.error);
            let ended = status == 400 && answer.error.as_deref() == Some("invalid_grant");
            return Err(if ended {
                Refusal::Ended
            } else {
                Refusal::Unavailable(None)
            });
        }
        let (Some(access), Some(refresh_token)) = (answer.access_token, answer.refresh_token)
        else {
            return Err(Refusal::Ended);
        };
        match verify(&access, &keys, &self.issuer, &self.client_id, now()) {
            Ok(verified) => Ok(Tokens {
                verified,
                refresh_token,
            }),
            Err(Refusal::Ended) => Err(Refusal::Ended),
            Err(Refusal::Unavailable(_)) => Err(Refusal::Unavailable(Some(refresh_token))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::{RsaPrivateKey, traits::PublicKeyParts};

    #[test]
    fn return_path_stays_on_this_site() {
        assert_eq!(local_path("/?episode=a-1"), "/?episode=a-1");
        for bad in [
            "",
            "//evil.example",
            "https://evil.example",
            "/\\evil",
            "/a\r\nb",
        ] {
            assert_eq!(local_path(bad), "/");
        }
    }

    #[test]
    fn accepts_only_tokens_for_this_app() {
        // A fixed key: generating one needs an RNG the test does not have.
        let p = BigUint::parse_bytes(b"d1bc79875e81dc58ad0a8cbe47bbed556f166d8b404e31e00a822f7def781f981ee4b58b85d0634bb9f0e19d727f06fce23c9eb765696f14d4d2d4f17193f20bac641d2191a6eb5eed74b0a5b8e8422b46768bfc9321848d59b561edfb5a671e6c5de2b1f0260ca6b312c905895cfa6573004d08120b61b3bf089f825397a0fd", 16).unwrap();
        let q = BigUint::parse_bytes(b"b53c7d1aca687a089d834971e0d2a1f2f06909b4187fe86091be841f437bcefeb5be50bb57c28697c72098c452d961fb049a637ef5cf2107c9155bfd60a07a598a639673a9fc2262fe16bea369c8409d5a75023062eea0a022605e04b1168b3883e5fb508acd62dc1a5825dd3ea60f0d40f2b1b080d8f4cb9792b2fadac42631", 16).unwrap();
        let key = RsaPrivateKey::from_p_q(p, q, BigUint::from(65537u32)).unwrap();
        let keys = [Jwk {
            kid: Some("k".into()),
            n: Some(base64url(&key.n().to_bytes_be())),
            e: Some(base64url(&key.e().to_bytes_be())),
        }];
        let good = serde_json::json!({"iss": "iss", "aud": "app", "client_id": "app", "sub": "eu_1", "exp": 100});
        let sign = |kid: &str, typ: &str, claims: &serde_json::Value| {
            let head = serde_json::json!({"alg": "RS256", "typ": typ, "kid": kid});
            let body = format!(
                "{}.{}",
                base64url(head.to_string().as_bytes()),
                base64url(claims.to_string().as_bytes())
            );
            let sig = key
                .sign(
                    Pkcs1v15Sign::new::<Sha256>(),
                    &Sha256::digest(body.as_bytes()),
                )
                .unwrap();
            format!("{body}.{}", base64url(&sig))
        };
        let check = |token: &str| verify(token, &keys, "iss", "app", 50_000);
        assert_eq!(
            check(&sign("k", "at+jwt", &good)).ok().unwrap().member_id,
            "eu_1"
        );
        assert!(matches!(
            check(&sign("k", "JWT", &good)),
            Err(Refusal::Ended)
        ));
        assert!(matches!(
            check(&sign("new", "at+jwt", &good)),
            Err(Refusal::Unavailable(_))
        ));
        for (field, value) in [
            ("iss", serde_json::json!("other")),
            ("aud", serde_json::json!("other")),
            ("client_id", serde_json::json!("other")),
            ("sub", serde_json::json!("us_1")),
            ("exp", serde_json::json!(-100)),
        ] {
            let mut claims = good.clone();
            claims[field] = value;
            assert!(matches!(
                check(&sign("k", "at+jwt", &claims)),
                Err(Refusal::Ended)
            ));
        }
        let mut tampered = sign("k", "at+jwt", &good);
        let forged = base64url(good.to_string().replace("eu_1", "eu_2").as_bytes());
        let parts: Vec<_> = tampered.split('.').map(str::to_owned).collect();
        tampered = format!("{}.{forged}.{}", parts[0], parts[2]);
        assert!(matches!(check(&tampered), Err(Refusal::Ended)));
    }
}
