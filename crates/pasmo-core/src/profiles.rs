use std::time::Duration;

use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyInit, block_padding::Pkcs7};
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use quick_xml::{Reader, events::Event};
use rand::{TryRng, rngs::SysRng};
use rsa::{PublicKey, pkcs8::DecodePublicKey};
use serde_json::{Value, json};

use crate::{Band, Profile, Shape};

const MAX_FILE: usize = 1024 * 1024;
const MAX_INDEX: usize = 8 * 1024 * 1024;
const PAGE_SIZE: usize = 20;
const INDEX: &str =
    "https://raw.githubusercontent.com/jaakkopasanen/AutoEq/master/results/INDEX.md";
const RESULTS: &str = "https://raw.githubusercontent.com/jaakkopasanen/AutoEq/master/results/";
const PUBLIC_KEY: &str = "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA0mPGrgZPDCPDd9m129qy\n+TV5HeLWDTJbNK5wlUAemqH3NyrOh3HUo+LbTbMf6J45AFDjNRCDiZZc3Y+uCici\n9fHn0dixbtuHOdJer0U/4xHloOgYmsTwhAh56njWQAyaqoi0R3nG0bpCgsi5omlS\nRqP5KyaybuKjPyZvGVn0IKnVVQx3AI1+p/5lWARv23nPNS9ehfKts5oeFdOAKgT2\nmvV80TzJHbc2mKU8XoBr0VgX4Ohgq/A+Ddv0Wz0bNAQJgzrFAN1lIg2NqktcGdzD\n/HHPIeGCYG2gB7ZADsGX6vGpSoeUj3anr25nojQVbZgEBeE/6nJZ793Qhq8vudep\nXQIDAQAB\n-----END PUBLIC KEY-----";

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Source {
    AutoEq,
    Community,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub code: Option<String>,
    pub author: Option<String>,
    pub source: Source,
    locator: Locator,
}

#[derive(Debug, Clone)]
enum Locator {
    AutoEq(String),
    Community(Profile),
}

fn scaled(s: &str, scale: f64, min: f64, max: f64) -> Result<i64> {
    let n: f64 = s.trim().parse()?;
    ensure!(
        n.is_finite() && n >= min && n <= max,
        "number outside representable range"
    );
    Ok((n * scale).round() as i64)
}
fn gain(s: &str) -> Result<i16> {
    Ok(scaled(s, 10.0, i16::MIN as f64 / 10.0, i16::MAX as f64 / 10.0)? as i16)
}
fn q(s: &str) -> Result<u16> {
    let n = scaled(s, 100.0, 0.005, u16::MAX as f64 / 100.0)? as u16;
    ensure!(n > 0, "Q must be positive");
    Ok(n)
}
fn shape(s: &str) -> Result<Shape> {
    match s {
        "PK" | "0" => Ok(Shape::Peak),
        "LSC" | "1" => Ok(Shape::LowShelf),
        "HSC" | "2" => Ok(Shape::HighShelf),
        _ => bail!("unsupported filter type"),
    }
}
fn code(s: Shape) -> &'static str {
    match s {
        Shape::Peak => "PK",
        Shape::LowShelf => "LSC",
        Shape::HighShelf => "HSC",
    }
}
fn kind(s: Shape) -> u8 {
    match s {
        Shape::Peak => 0,
        Shape::LowShelf => 1,
        Shape::HighShelf => 2,
    }
}
fn hz(s: &str) -> Result<u32> {
    let n = s.parse()?;
    ensure!(n > 0, "frequency must be positive");
    Ok(n)
}

/// Parses UTF-8 Equalizer APO parametric text or FiiO DSP XML without network access.
pub fn parse(bytes: &[u8]) -> Result<Profile> {
    ensure!(bytes.len() <= MAX_FILE, "profile is too large");
    let s = std::str::from_utf8(bytes)?
        .trim_start_matches('\u{feff}')
        .trim();
    if s.starts_with('<') {
        parse_xml(s)
    } else {
        parse_text(s)
    }
}
fn parse_text(s: &str) -> Result<Profile> {
    let mut preamp = None;
    let mut bands = Vec::new();
    for line in s
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
    {
        let t: Vec<_> = line.split_whitespace().collect();
        if t.first() == Some(&"Preamp:") {
            ensure!(
                t.len() == 3 && t[2] == "dB" && preamp.is_none(),
                "invalid preamp"
            );
            preamp = Some(gain(t[1])?);
        } else {
            ensure!(
                t.len() == 12
                    && t[0] == "Filter"
                    && t[2] == "ON"
                    && t[4] == "Fc"
                    && t[6] == "Hz"
                    && t[7] == "Gain"
                    && t[9] == "dB"
                    && t[10] == "Q",
                "invalid filter"
            );
            let index: usize = t[1]
                .strip_suffix(':')
                .context("invalid filter number")?
                .parse()?;
            ensure!(
                index == bands.len() + 1 && bands.len() < 128,
                "invalid filter sequence"
            );
            bands.push(Band {
                hz: hz(t[5])?,
                gain: gain(t[8])?,
                q: q(t[11])?,
                shape: shape(t[3])?,
            });
        }
    }
    ensure!(!bands.is_empty(), "profile has no filters");
    Ok(Profile {
        preamp: preamp.context("missing preamp")?,
        bands,
    })
}

fn parse_xml(s: &str) -> Result<Profile> {
    let mut reader = Reader::from_str(s);
    reader.config_mut().trim_text(true);
    let mut stack: Vec<String> = Vec::new();
    let mut preamp = None;
    let mut bands: Vec<(usize, [Option<String>; 4])> = Vec::new();
    let mut param: Option<String> = None;
    let mut root_seen = false;
    loop {
        match reader.read_event()? {
            event @ (Event::Start(_) | Event::Empty(_)) => {
                let (e, empty) = match event {
                    Event::Start(e) => (e, false),
                    Event::Empty(e) => (e, true),
                    _ => unreachable!(),
                };
                let tag = std::str::from_utf8(e.name().as_ref())?.to_owned();
                if stack.is_empty() {
                    ensure!(!root_seen && tag == "FiiO_DSP", "invalid XML root");
                    root_seen = true;
                }
                if tag == "eq" && stack.last().map(String::as_str) == Some("eqList") {
                    ensure!(bands.len() < 128, "too many bands");
                    let mut index = None;
                    for a in e.attributes() {
                        let a = a?;
                        if a.key.as_ref() == b"index" {
                            index = Some(std::str::from_utf8(&a.value)?.parse::<usize>()?);
                        }
                    }
                    bands.push((index.context("missing band index")?, Default::default()));
                }
                if tag == "param" {
                    ensure!(param.is_none(), "nested parameter");
                    for a in e.attributes() {
                        let a = a?;
                        if a.key.as_ref() == b"name" {
                            param = Some(std::str::from_utf8(&a.value)?.to_owned());
                        }
                    }
                    ensure!(param.is_some(), "missing parameter name");
                }
                if !empty {
                    stack.push(tag);
                } else if tag == "param" {
                    bail!("empty parameter");
                }
            }
            Event::Text(e) => {
                if let Some(name) = &param {
                    let value = std::str::from_utf8(e.as_ref())?.trim().to_owned();
                    if name == "masterGain"
                        && stack.iter().any(|x| x == "eqGroup")
                        && !stack.iter().any(|x| x == "eq")
                    {
                        ensure!(
                            preamp.replace(gain(&value)?).is_none(),
                            "duplicate master gain"
                        );
                    } else if stack.iter().any(|x| x == "eq") {
                        let idx = match name.as_str() {
                            "type" => 0,
                            "freq" => 1,
                            "gain" => 2,
                            "q" => 3,
                            _ => bail!("unknown band parameter"),
                        };
                        let slot = &mut bands.last_mut().context("orphan band")?.1[idx];
                        ensure!(slot.replace(value).is_none(), "duplicate band parameter");
                    } else {
                        bail!("unexpected parameter");
                    }
                } else if stack.is_empty() {
                    ensure!(
                        e.as_ref().iter().all(u8::is_ascii_whitespace),
                        "text outside root"
                    );
                }
            }
            Event::End(e) => {
                let tag = std::str::from_utf8(e.name().as_ref())?.to_owned();
                ensure!(
                    stack.pop().as_deref() == Some(tag.as_str()),
                    "mismatched XML tag"
                );
                if tag == "param" {
                    param = None;
                }
            }
            Event::GeneralRef(_)
                if param.is_none()
                    && matches!(
                        stack.last().map(String::as_str),
                        Some("styleName" | "description")
                    ) => {}
            Event::DocType(_) | Event::PI(_) | Event::GeneralRef(_) => {
                bail!("unsupported XML construct")
            }
            Event::Eof => break,
            Event::Decl(_) | Event::Comment(_) => {}
            _ => bail!("unsupported XML content"),
        }
    }
    ensure!(
        root_seen && stack.is_empty() && !bands.is_empty(),
        "incomplete XML profile"
    );
    bands.sort_by_key(|x| x.0);
    let mut result = Vec::with_capacity(bands.len());
    for (i, (index, fields)) in bands.into_iter().enumerate() {
        ensure!(index == i, "duplicate or missing band index");
        let [a, b, c, d] = fields;
        result.push(Band {
            shape: shape(&a.context("missing type")?)?,
            hz: hz(&b.context("missing frequency")?)?,
            gain: gain(&c.context("missing gain")?)?,
            q: q(&d.context("missing Q")?)?,
        });
    }
    Ok(Profile {
        preamp: preamp.context("missing master gain")?,
        bands: result,
    })
}

pub fn text(profile: &Profile) -> String {
    let mut out = format!("Preamp: {:.1} dB\n", profile.preamp as f64 / 10.0);
    for (i, b) in profile.bands.iter().enumerate() {
        out.push_str(&format!(
            "Filter {}: ON {} Fc {} Hz Gain {:.1} dB Q {:.2}\n",
            i + 1,
            code(b.shape),
            b.hz,
            b.gain as f64 / 10.0,
            b.q as f64 / 100.0
        ));
    }
    out
}
pub fn xml(profile: &Profile, name: &str) -> String {
    let name = quick_xml::escape::escape(name);
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<FiiO_DSP model=\"FIIO BTR17\" version=\"0.0.1\"><module name=\"EQ\"><eqGroup><param name=\"masterGain\">{:.1}</param><eqList>",
        profile.preamp as f64 / 10.0
    );
    for (i, b) in profile.bands.iter().enumerate() {
        out.push_str(&format!("<eq index=\"{i}\"><param name=\"type\">{}</param><param name=\"freq\">{}</param><param name=\"gain\">{:.1}</param><param name=\"q\">{:.2}</param></eq>", kind(b.shape), b.hz, b.gain as f64 / 10.0, b.q as f64 / 100.0));
    }
    out.push_str(&format!("</eqList></eqGroup></module><styleName>{name}</styleName><description></description></FiiO_DSP>"));
    out
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("pasmo/0.1")
        .build()?)
}
async fn bounded(response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let response = response.error_for_status()?;
    ensure!(
        response.content_length().is_none_or(|n| n <= limit as u64),
        "response too large"
    );
    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        ensure!(chunk.len() <= limit - body.len(), "response too large");
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}
fn page_offset(page: u32) -> Result<usize> {
    ensure!(page > 0, "pages start at 1");
    (page as usize - 1)
        .checked_mul(PAGE_SIZE)
        .context("page too large")
}

/// Search starts at page 1. AutoEQ and community search pages contain up to 20 results;
/// community browsing uses the server's 9-item pages. An empty page ends pagination.
pub async fn search(source: Source, query: &str, page: u32) -> Result<Vec<Entry>> {
    let offset = page_offset(page)?;
    ensure!(query.len() <= 512, "query too long");
    let client = client()?;
    match source {
        Source::AutoEq => {
            let body = bounded(client.get(INDEX).send().await?, MAX_INDEX).await?;
            let index = std::str::from_utf8(&body)?;
            let query = query.trim().to_lowercase();
            Ok(index
                .lines()
                .filter_map(index_entry)
                .filter(|e| e.name.to_lowercase().contains(&query))
                .skip(offset)
                .take(PAGE_SIZE)
                .collect())
        }
        Source::Community => community_search(&client, query.trim(), page, offset).await,
    }
}
fn index_entry(line: &str) -> Option<Entry> {
    let rest = line.strip_prefix("- [")?;
    let (name, rest) = rest.split_once("](")?;
    let (path, author) = rest.rsplit_once(") by ")?;
    let path = path.strip_prefix("./")?;
    // Only index-relative, non-traversing path components are allowed.
    let parts: Vec<_> = path.split('/').collect();
    if name.is_empty()
        || parts.len() < 2
        || parts.iter().any(|p| {
            let lower = p.to_ascii_lowercase();
            p.is_empty()
                || *p == "."
                || *p == ".."
                || p.contains(['?', '#', '\\'])
                || lower.contains("%2f")
                || lower.contains("%5c")
                || lower.contains("%2e")
        })
    {
        return None;
    }
    let url = format!("{RESULTS}{path}/{}%20ParametricEQ.txt", parts.last()?);
    Some(Entry {
        name: format!("{name} by {author}"),
        code: None,
        author: Some(author.to_owned()),
        source: Source::AutoEq,
        locator: Locator::AutoEq(url),
    })
}

/// Fetches an AutoEQ profile or returns the profile already supplied by FiiO.
pub async fn preview(entry: &Entry) -> Result<Profile> {
    match &entry.locator {
        Locator::Community(profile) => Ok(profile.clone()),
        Locator::AutoEq(url) => parse(&bounded(client()?.get(url).send().await?, MAX_FILE).await?),
    }
}

async fn community_search(
    client: &reqwest::Client,
    query: &str,
    page: u32,
    offset: usize,
) -> Result<Vec<Entry>> {
    let browse = query.is_empty();
    let fields = if browse {
        json!({"tag":["10-band"], "pageNumber":page, "pageSize":9, "totalRow":-1})
    } else {
        json!({"tag":["10-band"], "searchValue":query})
    };
    let public = PublicKey::from_public_key_pem(PUBLIC_KEY)?;
    let (key, envelope) = community_request(&fields, &public)?;
    let endpoint = if browse {
        "get-share-peq"
    } else {
        "search-peq"
    };
    let response = client
        .post(format!(
            "https://fiiocontrol.fiio.com/ucenter-api/{endpoint}"
        ))
        .header(
            "Accept",
            if browse {
                "application/vnd.fiio.v1+json"
            } else {
                "application/json"
            },
        )
        .json(&envelope)
        .send()
        .await?;
    let outer: Value = serde_json::from_slice(&bounded(response, MAX_INDEX).await?)?;
    let data = community_response(&outer, &key)?;
    community_entries(&data, browse, page, offset)
}

fn community_entries(data: &Value, browse: bool, page: u32, offset: usize) -> Result<Vec<Entry>> {
    let records = if browse {
        ensure!(
            data["pageNumber"].as_u64() == Some(page as u64),
            "unexpected FiiO page"
        );
        data["records"].as_array().context("missing FiiO records")?
    } else {
        data.as_array().context("invalid FiiO search response")?
    };
    let entries = records.iter().filter_map(community_entry);
    Ok(if browse {
        entries.collect()
    } else {
        entries.skip(offset).take(PAGE_SIZE).collect()
    })
}
fn community_request(fields: &Value, public: &PublicKey) -> Result<(String, Value)> {
    let mut random = [0u8; 16];
    SysRng
        .try_fill_bytes(&mut random)
        .map_err(|error| anyhow!("randomness unavailable: {error}"))?;
    let key = random
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let envelope = community_envelope(fields, &key, public)?;
    Ok((key, envelope))
}

fn community_envelope(fields: &Value, key: &str, public: &PublicKey) -> Result<Value> {
    let cipher = ecb::Encryptor::<aes::Aes256>::new_from_slice(key.as_bytes())
        .map_err(|_| anyhow!("invalid cipher key"))?
        .encrypt_padded_vec::<Pkcs7>(&serde_json::to_vec(fields)?);
    let wrapped = public.pkcs1v15_encrypt_with_rng(&mut SysRng, key.as_bytes())?;
    Ok(json!({"cipherSign": STANDARD.encode(wrapped), "cipherText": STANDARD.encode(cipher)}))
}

fn community_response(outer: &Value, key: &str) -> Result<Value> {
    ensure!(outer["code"].as_i64() == Some(200), "FiiO request rejected");
    let encrypted = STANDARD.decode(outer["data"].as_str().context("missing FiiO response")?)?;
    let plain = ecb::Decryptor::<aes::Aes256>::new_from_slice(key.as_bytes())
        .map_err(|_| anyhow!("invalid cipher key"))?
        .decrypt_padded_vec::<Pkcs7>(&encrypted)
        .map_err(|_| anyhow!("invalid FiiO response encryption"))?;
    Ok(serde_json::from_slice(&plain)?)
}

fn community_entry(v: &Value) -> Option<Entry> {
    let name = v["styleName"].as_str()?.trim();
    if name.is_empty() || name.len() > 1024 {
        return None;
    }
    let preamp = gain(&v["masterGain"].as_f64()?.to_string()).ok()?;
    let list = v["eqParamsJson"].as_array()?;
    if list.len() != 10 {
        return None;
    }
    let mut slots: [Option<Band>; 10] = [None; 10];
    for b in list {
        let pos = usize::try_from(b["position"].as_u64()?).ok()?;
        if pos >= slots.len() || slots[pos].is_some() {
            return None;
        }
        let freq = u32::try_from(b["frequency"].as_u64()?).ok()?;
        let g = b["gain"].as_f64()?;
        let quality = b["qValue"].as_f64()?;
        if !(20..=20000).contains(&freq)
            || !(-24.0..=12.0).contains(&g)
            || !(0.25..=8.0).contains(&quality)
            || !(-120..=120).contains(&preamp)
        {
            return None;
        }
        slots[pos] = Some(Band {
            hz: freq,
            gain: gain(&g.to_string()).ok()?,
            q: q(&quality.to_string()).ok()?,
            shape: shape(&b["filterType"].as_u64()?.to_string()).ok()?,
        });
    }
    let bands = slots.into_iter().collect::<Option<Vec<_>>>()?;
    let code = v["shareCode"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(str::to_owned);
    let author = v["peqUserName"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some(Entry {
        name: name.to_owned(),
        code,
        author,
        source: Source::Community,
        locator: Locator::Community(Profile { preamp, bands }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Profile {
        Profile {
            preamp: -65,
            bands: vec![
                Band {
                    hz: 1000,
                    gain: -35,
                    q: 70,
                    shape: Shape::LowShelf,
                },
                Band {
                    hz: 2000,
                    gain: 12,
                    q: 150,
                    shape: Shape::HighShelf,
                },
            ],
        }
    }
    #[test]
    fn roundtrip_formats() {
        let p = sample();
        assert_eq!(parse(text(&p).as_bytes()).unwrap(), p);
        assert_eq!(parse(xml(&p, "A & <B>").as_bytes()).unwrap(), p);
    }
    #[test]
    fn rejects_bad_values_and_filters() {
        assert!(parse(b"Preamp: NaN dB\nFilter 1: ON PK Fc 1 Hz Gain 0 dB Q 1").is_err());
        assert!(parse(b"Preamp: 0 dB\nFilter 1: OFF PK Fc 1 Hz Gain 0 dB Q 1").is_err());
        assert!(parse(b"<!DOCTYPE x><FiiO_DSP/>").is_err());
    }
    #[test]
    fn community_base64_envelope_and_response_offline() {
        let key = "0123456789abcdef0123456789abcdef";
        let fields = json!({"pageNumber": 1, "records": []});
        // AES-256-ECB with PKCS#7, independently generated with OpenSSL.
        let ciphertext = "PkVTl3juGQe0880I18KnCCnWmCDISALU1zYG3iTw9pk=";
        use rsa::{PrivateKey, pkcs8::DecodePrivateKey};
        let private =
            PrivateKey::from_pkcs8_pem(include_str!("testdata/community-fixture-private.txt"))
                .unwrap();
        let public =
            PublicKey::from_public_key_pem(include_str!("testdata/community-fixture-public.txt"))
                .unwrap();
        let envelope = community_envelope(&fields, key, &public).unwrap();
        assert_eq!(envelope["cipherText"], ciphertext);
        let sign = envelope["cipherSign"].as_str().unwrap();
        let sign_bytes = STANDARD.decode(sign).unwrap();
        assert_eq!(sign_bytes.len(), 256);
        assert_eq!(STANDARD.encode(&sign_bytes), sign);
        assert_eq!(
            private.pkcs1v15_decrypt(&sign_bytes).unwrap(),
            key.as_bytes()
        );
        assert_eq!(
            community_response(&json!({"code": 200, "data": ciphertext}), key).unwrap(),
            fields
        );
        assert_eq!(STANDARD.encode([0xfb, 0xff]), "+/8=");
        for invalid in ["-_8=", "+/8", "+/8!", "+/9="] {
            assert!(community_response(&json!({"code": 200, "data": invalid}), key).is_err());
        }
        assert!(community_response(&json!({"code": 500, "data": ciphertext}), key).is_err());
        assert!(community_response(&json!({"code": 200}), key).is_err());
        assert!(community_response(&json!({"code": 200, "data": "AAAA"}), key).is_err());
        // OpenSSL AES-256-ECB without padding encrypts an all-zero block, which is invalid PKCS#7.
        assert!(
            community_response(
                &json!({"code": 200, "data": "fb2IJy+yWTdpKjuBAEdBdQ=="}),
                key
            )
            .is_err()
        );
        assert!(community_response(&json!({"code": 200, "data": ciphertext}), "short").is_err());

        let (generated_key, generated) = community_request(&fields, &public).unwrap();
        assert_eq!(generated_key.len(), 32);
        assert!(
            generated_key
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        let wrapped = STANDARD
            .decode(generated["cipherSign"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            private.pkcs1v15_decrypt(&wrapped).unwrap(),
            generated_key.as_bytes()
        );
        assert_eq!(
            community_response(
                &json!({"code": 200, "data": generated["cipherText"]}),
                &generated_key
            )
            .unwrap(),
            fields
        );
        let embedded = PublicKey::from_public_key_pem(PUBLIC_KEY).unwrap();
        assert!(community_request(&fields, &embedded).is_ok());
    }
    #[tokio::test]
    async fn community_catalog_modes_preview_and_reject_bad_responses() {
        // Source and MIT license for the adapted AutoEq profile are in testdata/autoeq-license.txt.
        let record = json!({
            "styleName": "HIFIMAN Edition XS", "masterGain": -4.8,
            "eqParamsJson": [
                {"position":0,"frequency":105,"gain":5.8,"qValue":0.70,"filterType":1},
                {"position":1,"frequency":87,"gain":-2.8,"qValue":0.33,"filterType":0},
                {"position":2,"frequency":1896,"gain":4.0,"qValue":1.92,"filterType":0},
                {"position":3,"frequency":2896,"gain":-3.7,"qValue":3.11,"filterType":0},
                {"position":4,"frequency":1420,"gain":1.3,"qValue":3.89,"filterType":0},
                {"position":5,"frequency":10000,"gain":-5.8,"qValue":0.70,"filterType":2},
                {"position":6,"frequency":5585,"gain":1.7,"qValue":6.00,"filterType":0},
                {"position":7,"frequency":70,"gain":-0.4,"qValue":2.12,"filterType":0},
                {"position":8,"frequency":111,"gain":0.4,"qValue":1.64,"filterType":0},
                {"position":9,"frequency":927,"gain":-0.9,"qValue":6.00,"filterType":0}
            ]
        });
        let expected = Profile {
            preamp: -48,
            bands: vec![
                Band {
                    hz: 105,
                    gain: 58,
                    q: 70,
                    shape: Shape::LowShelf,
                },
                Band {
                    hz: 87,
                    gain: -28,
                    q: 33,
                    shape: Shape::Peak,
                },
                Band {
                    hz: 1896,
                    gain: 40,
                    q: 192,
                    shape: Shape::Peak,
                },
                Band {
                    hz: 2896,
                    gain: -37,
                    q: 311,
                    shape: Shape::Peak,
                },
                Band {
                    hz: 1420,
                    gain: 13,
                    q: 389,
                    shape: Shape::Peak,
                },
                Band {
                    hz: 10000,
                    gain: -58,
                    q: 70,
                    shape: Shape::HighShelf,
                },
                Band {
                    hz: 5585,
                    gain: 17,
                    q: 600,
                    shape: Shape::Peak,
                },
                Band {
                    hz: 70,
                    gain: -4,
                    q: 212,
                    shape: Shape::Peak,
                },
                Band {
                    hz: 111,
                    gain: 4,
                    q: 164,
                    shape: Shape::Peak,
                },
                Band {
                    hz: 927,
                    gain: -9,
                    q: 600,
                    shape: Shape::Peak,
                },
            ],
        };
        let key = "0123456789abcdef0123456789abcdef";
        let public =
            PublicKey::from_public_key_pem(include_str!("testdata/community-fixture-public.txt"))
                .unwrap();
        for (browse, data) in [
            (true, json!({"pageNumber": 1, "records": [record.clone()]})),
            (false, json!([record.clone()])),
        ] {
            let envelope = community_envelope(&data, key, &public).unwrap();
            let decoded =
                community_response(&json!({"code": 200, "data": envelope["cipherText"]}), key)
                    .unwrap();
            let entries = community_entries(&decoded, browse, 1, 0).unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].name, "HIFIMAN Edition XS");
            assert_eq!(preview(&entries[0]).await.unwrap(), expected);
        }
        assert!(community_entries(&json!({"pageNumber": 2, "records": []}), true, 1, 0).is_err());
        assert!(community_entries(&json!({"records": []}), false, 1, 0).is_err());
        let mut malformed = record;
        malformed["eqParamsJson"][9]["position"] = json!(0);
        assert!(
            community_entries(&json!([malformed]), false, 1, 0)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn index_paths_cannot_escape() {
        assert!(index_entry("- [x](./a/../x) by y").is_none());
        assert!(index_entry("- [x](./a/%2e%2e/x) by y").is_none());
        assert!(index_entry("- [x](./a/b) by y").is_some());
    }
    #[test]
    fn pages_are_one_based() {
        assert!(page_offset(0).is_err());
        assert_eq!(page_offset(2).unwrap(), PAGE_SIZE);
    }
}
