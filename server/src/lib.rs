use serde::{Deserialize, Serialize};
use worker::*;
mod access;
mod http;
mod members;
mod series;
mod shop;
use access::{ImageAccess, PaidEpisode};
use std::hash::{Hash, Hasher};

const MAX_IMAGE: usize = 16 * 1024 * 1024;
#[derive(Deserialize, Serialize)]
struct Episode {
    title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cover: Option<String>,
    blocks: Vec<Block>,
}
#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Block {
    Image { src: String, alt: String },
    Caption { text: String },
    Speech { speaker: String, text: String },
    Spacer { size: String },
    Ending { text: String },
}
fn slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}
fn image_name(s: &str) -> bool {
    s.rsplit_once('.')
        .is_some_and(|(stem, ext)| slug(stem) && matches!(ext, "png" | "jpg" | "webp"))
}
fn headers(content_type: &str, cache: &str) -> Result<Headers> {
    let h = Headers::new();
    h.set("Content-Type", content_type)?;
    h.set("Cache-Control", cache)?;
    h.set("X-Content-Type-Options", "nosniff")?;
    h.set("Content-Security-Policy", "default-src 'self'; img-src 'self'; script-src 'self' https://js.stripe.com https://*.js.stripe.com; connect-src 'self' https://api.stripe.com; frame-src https://js.stripe.com https://*.js.stripe.com https://hooks.stripe.com; style-src 'self'; frame-ancestors 'none'")?;
    Ok(h)
}
async fn catalog(bucket: &Bucket, include_paid: bool) -> Result<Response> {
    // A publish changes the generation, so a cached index can never hide it indefinitely.
    let generation = bucket
        .head("catalog/generation")
        .await?
        .map(|o| o.etag())
        .unwrap_or_default();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    include_str!("../../content/catalog.json").hash(&mut hasher);
    include_str!("series.rs").hash(&mut hasher);
    include_str!("lib.rs").hash(&mut hasher);
    include_str!("access.rs").hash(&mut hasher);
    let index_key = format!(
        "catalog/index-{}-{:x}.json",
        if include_paid { "web-v1" } else { "v2" },
        hasher.finish()
    );
    if let Some(index) = bucket.get(&index_key).execute().await? {
        if index.custom_metadata()?.get("generation") == Some(&generation) {
            let bytes = index.body().ok_or("Missing index body")?.bytes().await?;
            return Ok(Response::from_bytes(bytes)?
                .with_headers(headers("application/json", "public, max-age=30")?));
        }
    }
    let metadata: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../../content/catalog.json"))?;
    let mut keys = Vec::new();
    let prefixes: &[&str] = if include_paid {
        &["episodes/", "paid/"]
    } else {
        &["episodes/"]
    };
    for prefix in prefixes {
        let list = bucket.list().prefix(*prefix).limit(1000).execute().await?;
        keys.extend(list.objects().iter().map(|o| (o.key(), *prefix)));
    }
    let mut groups = std::collections::BTreeMap::<
        String,
        Vec<(series::SeriesInfo, String, String, String, String, bool)>,
    >::new();
    for (key, prefix) in keys {
        let paid = prefix == "paid/";
        let id = key.trim_start_matches(prefix).trim_end_matches(".json");
        if !slug(id) {
            continue;
        }
        let Some(object) = bucket.get(&key).execute().await? else {
            continue;
        };
        let revision = object.etag();
        let ep: Episode =
            serde_json::from_slice(&object.body().ok_or("Missing body")?.bytes().await?)?;
        let Some(cover) = ep.cover.as_ref().or_else(|| {
            ep.blocks.iter().find_map(|b| {
                if let Block::Image { src, .. } = b {
                    Some(src)
                } else {
                    None
                }
            })
        }) else {
            continue;
        };
        let info = series::identify(id, &ep.title);
        groups.entry(info.id.clone()).or_default().push((
            info,
            id.to_owned(),
            ep.subtitle.unwrap_or_else(|| ep.title.clone()),
            format!("/images/{id}/{cover}"),
            revision,
            paid,
        ));
    }
    let mut titles = Vec::new();
    for (series_id, mut entries) in groups {
        entries.sort_by(|a, b| (a.0.number, a.0.rank, &a.1).cmp(&(b.0.number, b.0.rank, &b.1)));
        let revisions: Vec<_> = entries.iter().map(|e| e.4.as_str()).collect();
        let revision = revisions.join(":");
        let meta = metadata
            .iter()
            .find(|m| m["id"].as_str() == Some(series_id.as_str()));
        let episodes: Vec<_> = entries.iter().map(|(info, id, subtitle, _, revision, paid)| {
            let local_id = id.strip_prefix(&format!("{series_id}-")).unwrap_or(id);
            let episode_meta = meta.and_then(|m| m["episodes"].as_array()).and_then(|eps| {
                eps.iter().find(|e| e["id"].as_str() == Some(local_id))
                    .or_else(|| eps.iter().find(|e| e["number"].as_u64() == Some(u64::from(info.number))))
            });
            let chapter_title = series::chapter_title(id, episode_meta.and_then(|e| e["title"].as_str()).unwrap_or(subtitle));
            let mut episode = serde_json::json!({
                "id": id, "number": info.number, "title": chapter_title, "edition": "",
                "revision": revision, "reader": format!("/?episode={id}"), "background": "#111111"
            });
            if *paid {
                episode["access"] = serde_json::json!({"priceYen": access::PRICE_YEN});
            }
            episode
        }).collect();
        titles.push(serde_json::json!({
            "id": format!("online-{series_id}"), "title": meta.and_then(|m| m["title"].as_str()).unwrap_or(&entries[0].0.title),
            "genre": meta.and_then(|m| m["genre"].as_str()).unwrap_or("Webtoon"), "revision": revision, "image": entries[0].3,
            "tagline": meta.and_then(|m| m["tagline"].as_str()).unwrap_or(""),
            "synopsis": meta.and_then(|m| m["synopsis"].as_str()).unwrap_or("配信中のWebtoon"), "episodes": episodes
        }));
    }
    let bytes = serde_json::to_vec(&titles)?;
    bucket
        .put(index_key, bytes.clone())
        .custom_metadata(std::collections::HashMap::from([(
            "generation".into(),
            generation,
        )]))
        .execute()
        .await?;
    Ok(Response::from_bytes(bytes)?
        .with_headers(headers("application/json", "public, max-age=30")?))
}
async fn stored_paid(bucket: &Bucket, id: &str) -> Result<Option<PaidEpisode>> {
    let Some(object) = bucket.get(format!("paid/{id}.json")).execute().await? else {
        return Ok(None);
    };
    let bytes = object.body().ok_or("Missing body")?.bytes().await?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| Error::from("Invalid stored paid episode"))
}
/// Whether this reader may read the paid part. Every way to unlock an episode
/// belongs here. `ask` also checks an unfinished payment with TACHYON.
async fn unlocked(req: &Request, env: &Env, id: &str, ask: bool) -> Result<bool> {
    let (Some(members), Some(shop)) = (members::Members::from_env(env), shop::Shop::from_env(env))
    else {
        return Ok(false);
    };
    let db = env.d1("DB")?;
    let Some(member) = members.member(req, &db).await? else {
        return Ok(false);
    };
    let info = series::identify(id, "");
    shop.owns(&db, &member, &info.id, info.number, ask).await
}
/// Starts or continues buying one episode.
async fn buy(req: &mut Request, env: &Env) -> Result<Response> {
    let (Some(members), Some(shop)) = (members::Members::from_env(env), shop::Shop::from_env(env))
    else {
        return Response::error("Not found", 404);
    };
    if !members.same_origin(req)? {
        return Response::error("Forbidden", 403);
    }
    let db = env.d1("DB")?;
    let Some(member) = members.member(req, &db).await? else {
        return Response::error("Unauthorized", 401);
    };
    let body: serde_json::Value = req.json().await.unwrap_or_default();
    let id = body["episode"].as_str().unwrap_or_default();
    if !slug(id) || stored_paid(&env.bucket("MANGA")?, id).await?.is_none() {
        return Response::error("Not found", 404);
    }
    let info = series::identify(id, "");
    let form = shop.buy(&db, &member, &info.id, info.number).await?;
    private_json(&serde_json::json!({"purchased": form.is_none(), "payment": form}))
}
/// A reason to refuse publishing, or None. Images must already be uploaded.
async fn publish_error(
    bucket: &Bucket,
    id: &str,
    ep: &Episode,
) -> Result<Option<(&'static str, u16)>> {
    if ep.title.trim().is_empty()
        || ep.title.len() > 500
        || ep.blocks.is_empty()
        || ep.blocks.len() > 500
    {
        return Ok(Some(("Invalid episode", 400)));
    }
    if let Some(cover) = &ep.cover {
        if !image_name(cover) || bucket.head(format!("images/{id}/{cover}")).await?.is_none() {
            return Ok(Some(("Upload a valid cover before publishing", 409)));
        }
    }
    let mut images = 0;
    for block in &ep.blocks {
        if let Block::Image { src, .. } = block {
            if !image_name(src) {
                return Ok(Some(("Invalid image name", 400)));
            }
            if bucket.head(format!("images/{id}/{src}")).await?.is_none() {
                return Ok(Some(("Upload images before publishing", 409)));
            }
            images += 1;
        }
    }
    Ok((images == 0).then_some(("An image is required", 400)))
}
async fn image(bucket: &Bucket, id: &str, name: &str, cache: &str) -> Result<Response> {
    let Some(obj) = bucket.get(format!("images/{id}/{name}")).execute().await? else {
        return Response::error("Not found", 404);
    };
    let mime = obj
        .http_metadata()
        .content_type
        .unwrap_or("application/octet-stream".into());
    Ok(
        Response::from_stream(obj.body().ok_or("Missing body")?.stream()?)?
            .with_headers(headers(&mime, cache)?),
    )
}
/// Sign-in routes. Everything else keeps working while sign-in is not set up.
async fn account_route(req: &Request, env: &Env, path: &str) -> Result<Option<Response>> {
    let members = members::Members::from_env(env);
    let known = matches!(
        (req.method(), path),
        (
            Method::Get,
            "/api/me" | "/api/library" | "/sign-in" | "/callback" | "/account"
        ) | (Method::Post, "/sign-out")
    );
    if !known {
        return Ok(None);
    }
    let Some(members) = members else {
        if path == "/api/me" {
            return Ok(Some(private_json(
                &serde_json::json!({"signInAvailable": false, "signedIn": false, "purchaseAvailable": false}),
            )?));
        }
        return Response::error("Not found", 404).map(Some);
    };
    if req.method() == Method::Post && !members.same_origin(req)? {
        return Response::error("Forbidden", 403).map(Some);
    }
    let db = env.d1("DB")?;
    match path {
        "/api/me" => {
            let signed_in = members.member(req, &db).await?.is_some();
            private_json(&serde_json::json!({
                "signInAvailable": true, "signedIn": signed_in,
                "purchaseAvailable": shop::Shop::from_env(env).is_some()
            }))
        }
        "/api/library" => {
            let Some(member) = members.member(req, &db).await? else {
                return Response::error("Unauthorized", 401).map(Some);
            };
            let purchases = match shop::Shop::from_env(env) {
                Some(shop) => shop.purchases(&db, &member).await?,
                None => Vec::new(),
            };
            private_json(&serde_json::to_value(purchases)?)
        }
        "/sign-in" => members.sign_in(req),
        "/callback" => members.callback(req, &db).await,
        "/account" => members.account(),
        _ => members.sign_out(req, &db).await,
    }
    .map(Some)
}
fn private_json(value: &serde_json::Value) -> Result<Response> {
    Ok(Response::from_json(value)?.with_headers(headers("application/json", "private, no-store")?))
}
async fn handle(mut req: Request, env: Env) -> Result<Response> {
    let path = req.path();
    if req.method() == Method::Get {
        let asset = match path.as_str() {
            "/" => Some((
                include_str!("../web/index.html"),
                "text/html; charset=utf-8",
            )),
            "/app.js" => Some((
                include_str!("../web/app.js"),
                "text/javascript; charset=utf-8",
            )),
            "/style.css" => Some((include_str!("../web/style.css"), "text/css; charset=utf-8")),
            _ => None,
        };
        if let Some((body, mime)) = asset {
            return Ok(Response::ok(body)?.with_headers(headers(mime, "no-cache")?));
        }
        if path == "/health" {
            return Response::from_json(&serde_json::json!({"status":"ok"}));
        }
    }
    if let Some(response) = account_route(&req, &env, &path).await? {
        return Ok(response);
    }
    let parts: Vec<_> = path.trim_matches('/').split('/').collect();
    let admin = parts.first() == Some(&"admin");
    if admin {
        let token = env.secret("ADMIN_TOKEN")?.to_string();
        if token.len() < 32
            || req.headers().get("Authorization")?.as_deref() != Some(&format!("Bearer {token}"))
        {
            return Response::error("Unauthorized", 401);
        }
        if req.method() == Method::Put {
            let limit = if parts.get(1) == Some(&"images") {
                MAX_IMAGE
            } else {
                256 * 1024
            };
            let declared = req
                .headers()
                .get("Content-Length")?
                .and_then(|v| v.parse::<usize>().ok());
            if declared.is_none() {
                return Response::error("Content-Length required", 411);
            }
            if declared.unwrap() > limit {
                return Response::error("Too large", 413);
            }
        }
    }
    match (req.method(), parts.as_slice()) {
        (Method::Post, ["api", "purchases"]) => return buy(&mut req, &env).await,
        // The path TACHYON forwards payment events to.
        (Method::Post, ["v1", "webhooks", "tachyon", "stripe", tenant]) => {
            let Some(shop) = shop::Shop::from_env(&env) else {
                return Response::error("Not found", 404);
            };
            let status = shop.webhook(&mut req, &env.d1("DB")?, tenant).await?;
            return Ok(Response::empty()?.with_status(status));
        }
        _ => {}
    }
    let bucket = env.bucket("MANGA")?;
    match (req.method(), parts.as_slice()) {
        (Method::Get, ["api", "v1", "catalog"]) => catalog(&bucket, false).await,
        // The Web catalog also lists paid episodes; v1 feeds the iOS app and stays free only.
        (Method::Get, ["api", "v2", "catalog"]) => catalog(&bucket, true).await,
        (Method::Get, ["admin", "images", id, name]) if slug(id) && image_name(name) => {
            image(&bucket, id, name, "no-store").await
        }
        (Method::Get, ["api", "episodes"]) => {
            let list = bucket
                .list()
                .prefix("episodes/")
                .limit(1000)
                .execute()
                .await?;
            let ids: Vec<_> = list
                .objects()
                .iter()
                .map(|o| {
                    o.key()
                        .trim_start_matches("episodes/")
                        .trim_end_matches(".json")
                        .to_owned()
                })
                .collect();
            Ok(Response::from_json(&ids)?.with_headers(headers("application/json", "no-store")?))
        }
        (Method::Get, ["api", "episodes", id]) if slug(id) => {
            let Some(obj) = bucket.get(format!("episodes/{id}.json")).execute().await? else {
                let Some(paid) = stored_paid(&bucket, id).await? else {
                    return Response::error("Not found", 404);
                };
                let body = paid.reader_json(unlocked(&req, &env, id, true).await?)?;
                return Ok(Response::from_json(&body)?
                    .with_headers(headers("application/json", "private, no-store")?));
            };
            let etag = obj.http_etag();
            let bytes = obj.body().ok_or("Missing body")?.bytes().await?;
            let h = headers("application/json", "no-cache")?;
            h.set("ETag", &etag)?;
            Ok(Response::from_bytes(bytes)?.with_headers(h))
        }
        (Method::Get, ["images", id, name]) if slug(id) && image_name(name) => {
            // Only images referenced by a published episode are public.
            let Some(episode) = bucket.get(format!("episodes/{id}.json")).execute().await? else {
                let Some(paid) = stored_paid(&bucket, id).await? else {
                    return Response::error("Not found", 404);
                };
                return match paid.image_access(name, unlocked(&req, &env, id, false).await?) {
                    ImageAccess::Public => image(&bucket, id, name, "public, max-age=300").await,
                    ImageAccess::Buyer => image(&bucket, id, name, "private, no-store").await,
                    ImageAccess::Denied => Response::error("Not found", 404),
                };
            };
            let ep: Episode =
                serde_json::from_slice(&episode.body().ok_or("Missing body")?.bytes().await?)
                    .map_err(|_| Error::from("Invalid stored episode"))?;
            if ep.cover.as_deref() != Some(*name)
                && !ep
                    .blocks
                    .iter()
                    .any(|b| matches!(b, Block::Image { src, .. } if src == name))
            {
                return Response::error("Not found", 404);
            }
            image(&bucket, id, name, "public, max-age=300").await
        }
        (Method::Put, ["admin", "images", id, name]) if slug(id) && image_name(name) => {
            let mime = match name.rsplit('.').next().unwrap_or_default() {
                "png" => "image/png",
                "jpg" => "image/jpeg",
                _ => "image/webp",
            };
            if req.headers().get("Content-Type")?.as_deref() != Some(mime) {
                return Response::error("Invalid Content-Type", 415);
            }
            let bytes = req.bytes().await?;
            if bytes.is_empty() || bytes.len() > MAX_IMAGE {
                return Response::error("Invalid size", 413);
            }
            let valid = match mime {
                "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                "image/jpeg" => bytes.starts_with(b"\xff\xd8\xff"),
                _ => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
            };
            if !valid {
                return Response::error("Invalid image", 415);
            }
            let key = format!("images/{id}/{name}");
            // Published image names are immutable; upload a new name to replace one.
            let result = bucket
                .put(key, bytes)
                .http_metadata(worker::HttpMetadata {
                    content_type: Some(mime.into()),
                    ..Default::default()
                })
                .only_if(worker::Conditional {
                    etag_does_not_match: Some("*".into()),
                    ..Default::default()
                })
                .execute()
                .await?;
            if result.is_none() {
                return Response::error("Image already exists", 409);
            }
            Response::empty().map(|r| r.with_status(201))
        }
        (Method::Delete, ["admin", "images", id]) if slug(id) => {
            // Published episodes must be withdrawn before their image objects are purged.
            if bucket.head(format!("episodes/{id}.json")).await?.is_some()
                || bucket.head(format!("paid/{id}.json")).await?.is_some()
            {
                return Response::error("Unpublish the episode before purging images", 409);
            }
            let prefix = format!("images/{id}/");
            let page = bucket.list().prefix(&prefix).limit(1000).execute().await?;
            let keys: Vec<String> = page.objects().iter().map(|object| object.key()).collect();
            let deleted = keys.len();
            if !keys.is_empty() {
                bucket.delete_multiple(keys).await?;
            }
            // Each call removes the first page, so retries also recover partial deletions.
            let remaining = !bucket
                .list()
                .prefix(&prefix)
                .limit(1)
                .execute()
                .await?
                .objects()
                .is_empty();
            Ok(Response::from_json(
                &serde_json::json!({"deleted": deleted, "remaining": remaining}),
            )?
            .with_headers(headers("application/json", "no-store")?))
        }
        (Method::Get, ["admin", "paid-episodes", id]) if slug(id) => {
            let Some(paid) = stored_paid(&bucket, id).await? else {
                return Response::error("Not found", 404);
            };
            Ok(Response::from_json(&paid)?.with_headers(headers("application/json", "no-store")?))
        }
        (Method::Delete, ["admin", kind @ ("episodes" | "paid-episodes"), id]) if slug(id) => {
            let prefix = if *kind == "episodes" {
                "episodes"
            } else {
                "paid"
            };
            let key = format!("{prefix}/{id}.json");
            bucket.delete(&key).await?;
            // R2 ETags are content based. Never reuse a generation, including retries
            // for missing episodes, or an old catalog index could become valid.
            let mutation = format!(
                "{}-{:x}-{:x}",
                Date::now().as_millis(),
                js_sys::Math::random().to_bits(),
                js_sys::Math::random().to_bits()
            );
            bucket
                .put("catalog/generation", format!("deleted-{mutation}-{id}"))
                .execute()
                .await?;
            Response::empty().map(|r| r.with_status(204))
        }
        (Method::Put, ["admin", "episodes", id]) if slug(id) => {
            let bytes = req.bytes().await?;
            if bytes.len() > 256 * 1024 {
                return Response::error("Too large", 413);
            }
            // Never publish a paid manuscript for free, by payload or by ID.
            let is_paid = |v: &serde_json::Value| v.get("previewBlocks").is_some();
            if serde_json::from_slice(&bytes).is_ok_and(|v| is_paid(&v))
                || bucket.head(format!("paid/{id}.json")).await?.is_some()
            {
                return Response::error("This is a paid episode", 409);
            }
            let Ok(ep) = serde_json::from_slice::<Episode>(&bytes) else {
                return Response::error("Invalid episode JSON", 400);
            };
            if let Some((message, status)) = publish_error(&bucket, id, &ep).await? {
                return Response::error(message, status);
            }
            let published = bucket
                .put(format!("episodes/{id}.json"), serde_json::to_vec(&ep)?)
                .execute()
                .await?
                .ok_or("Episode was not stored")?;
            bucket
                .put("catalog/generation", format!("{}-{id}", published.etag()))
                .execute()
                .await?;
            Response::empty().map(|r| r.with_status(204))
        }
        (Method::Put, ["admin", "paid-episodes", id]) if slug(id) => {
            let bytes = req.bytes().await?;
            if bytes.len() > 256 * 1024 {
                return Response::error("Too large", 413);
            }
            let Ok(paid) = serde_json::from_slice::<PaidEpisode>(&bytes) else {
                return Response::error("Invalid episode JSON", 400);
            };
            if let Err(message) = paid.validate() {
                return Response::error(message, 400);
            }
            if bucket.head(format!("episodes/{id}.json")).await?.is_some() {
                return Response::error("This episode is already free", 409);
            }
            if let Some((message, status)) = publish_error(&bucket, id, &paid.episode).await? {
                return Response::error(message, status);
            }
            let published = bucket
                .put(format!("paid/{id}.json"), serde_json::to_vec(&paid)?)
                .execute()
                .await?
                .ok_or("Episode was not stored")?;
            bucket
                .put(
                    "catalog/generation",
                    format!("{}-paid-{id}", published.etag()),
                )
                .execute()
                .await?;
            Response::empty().map(|r| r.with_status(204))
        }
        (Method::Post, ["admin", "members", "erase-withdrawn"]) => {
            let Some(members) = members::Members::from_env(&env) else {
                return Response::error("Sign-in is not set up", 409);
            };
            let erased = members.erase_all_withdrawn(&env.d1("DB")?).await?;
            private_json(&serde_json::json!({"erased": erased}))
        }
        _ => Response::error("Not found", 404),
    }
}
#[event(fetch)]
pub async fn main(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    match handle(req, env).await {
        Ok(response) => Ok(response),
        Err(error) => {
            console_error!("{error}");
            Response::error("Service unavailable", 503)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_path_traversal_and_active_formats() {
        for name in ["../x.png", "x.svg", "x.html", "x/y.png", ".png"] {
            assert!(!image_name(name));
        }
        assert!(image_name("01-rebirth.png"));
        assert!(!slug("../private"));
    }
    #[test]
    fn reads_existing_episode_format() {
        let published = serde_json::json!({
            "title": "作品", "subtitle": "第一話", "cover": "cover.jpg",
            "blocks": [
                {"type": "image", "src": "01.png", "alt": "絵"},
                {"type": "spacer", "size": "phone-940"},
                {"type": "speech", "speaker": "主人公", "text": "台詞"}
            ]
        });
        let ep: Episode = serde_json::from_value(published.clone()).unwrap();
        assert_eq!(serde_json::to_value(&ep).unwrap(), published);
    }
}
