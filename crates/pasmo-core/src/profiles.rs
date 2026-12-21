use std::time::Duration;

use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyInit, block_padding::Pkcs7};
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use rand::{TryRng, rngs::SysRng};
use rsa::{PublicKey, pkcs8::DecodePublicKey};
use serde_json::{Value, json};

use crate::{Band, Profile, Shape};

mod fiio;
pub use fiio::{ControlDocument, ControlExportError, exact_decimal, valid_xml_text};

pub const MAX_FILE: usize = 1024 * 1024;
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
fn apo_shape(s: &str) -> Result<Shape> {
    if let [digit @ b'0'..=b'6'] = s.as_bytes() {
        return Shape::from_code(digit - b'0').context("unsupported filter type");
    }
    match s {
        "PK" => Ok(Shape::Peak),
        "LSC" | "LS" | "LSQ" => Ok(Shape::LowShelf),
        "HSC" | "HS" | "HSQ" => Ok(Shape::HighShelf),
        "BP" | "BPQ" => Ok(Shape::BandPass),
        "LP" | "LPQ" => Ok(Shape::LowPass),
        "HP" | "HPQ" => Ok(Shape::HighPass),
        "AP" | "APQ" => Ok(Shape::AllPass),
        _ => bail!("unsupported filter type"),
    }
}
fn code(s: Shape) -> &'static str {
    match s {
        Shape::Peak => "PK",
        Shape::LowShelf => "LSC",
        Shape::HighShelf => "HSC",
        Shape::BandPass => "BP",
        Shape::LowPass => "LP",
        Shape::HighPass => "HP",
        Shape::AllPass => "AP",
    }
}
fn kind(s: Shape) -> u8 {
    s.code()
}
fn hz(s: &str) -> Result<u32> {
    let n = s.parse()?;
    ensure!(n > 0, "frequency must be positive");
    Ok(n)
}

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("profile exceeds the 1 MiB limit")]
    TooLarge,
    #[error("profile must be UTF-8")]
    Encoding,
    #[error("invalid Equalizer APO profile: {0}")]
    Text(#[source] anyhow::Error),
    #[error("invalid XML profile: {0}")]
    Xml(#[source] anyhow::Error),
    #[error("FiiO Control has a number outside the exact representable range")]
    XmlNumber,
    #[error("unsupported XML profile layout or version")]
    UnknownXml,
    #[error("FiiO DSP 1.0 uses unverified EQ codes and has no masterGain; no curve was imported")]
    Dsp,
}

#[derive(Debug)]
pub struct ImportedProfile {
    pub profile: Profile,
    pub control: Option<ControlDocument>,
}

/// Parses a local profile and retains the source of a FiiO Control document.
pub fn import(bytes: &[u8]) -> std::result::Result<ImportedProfile, ImportError> {
    if bytes.len() > MAX_FILE {
        return Err(ImportError::TooLarge);
    }
    let input = std::str::from_utf8(bytes).map_err(|_| ImportError::Encoding)?;
    let body = input.strip_prefix('\u{feff}').unwrap_or(input);
    if body.trim_start().starts_with('<') {
        fiio::import(input, body)
    } else {
        Ok(ImportedProfile {
            profile: parse_text(body.trim()).map_err(ImportError::Text)?,
            control: None,
        })
    }
}

/// Parses a profile without retaining its source document.
pub fn parse(bytes: &[u8]) -> Result<Profile> {
    Ok(import(bytes)?.profile)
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
                t.len() >= 8 && t[0] == "Filter" && t[2] == "ON" && t[4] == "Fc" && t[6] == "Hz",
                "invalid filter"
            );
            let filter_shape = apo_shape(t[3])?;
            let rest = &t[7..];
            let (filter_gain, quality) = match rest {
                ["Gain", value, "dB", "Q", q] => (gain(value)?, *q),
                ["Q", q] if !filter_shape.uses_gain() => (0, *q),
                _ => bail!("invalid filter parameters"),
            };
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
                gain: filter_gain,
                q: q(quality)?,
                shape: filter_shape,
            });
        }
    }
    ensure!(!bands.is_empty(), "profile has no filters");
    Ok(Profile {
        preamp: preamp.context("missing preamp")?,
        bands,
    })
}

pub fn text(profile: &Profile) -> String {
    let mut out = format!("Preamp: {:.1} dB\n", profile.preamp as f64 / 10.0);
    for (i, b) in profile.bands.iter().enumerate() {
        if b.shape.uses_gain() {
            out.push_str(&format!(
                "Filter {}: ON {} Fc {} Hz Gain {:.1} dB Q {:.2}\n",
                i + 1,
                code(b.shape),
                b.hz,
                b.gain as f64 / 10.0,
                b.q as f64 / 100.0
            ));
        } else {
            out.push_str(&format!(
                "Filter {}: ON {} Fc {} Hz Q {:.2}\n",
                i + 1,
                code(b.shape),
                b.hz,
                b.q as f64 / 100.0
            ));
        }
    }
    out
}
pub fn xml(profile: &Profile, name: &str) -> String {
    let name = quick_xml::escape::escape(name).replace('\r', "&#13;");
    let model = if profile.bands.iter().any(|b| b.shape.code() > 2) {
        "FIIO BTR13"
    } else {
        "FIIO BTR17"
    };
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<FiiO_DSP model=\"{model}\" version=\"0.0.1\"><module name=\"EQ\"><eqGroup><param name=\"masterGain\">{:.1}</param><eqList>",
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

fn community_shape(value: &Value) -> Option<Shape> {
    match value.as_u64()? {
        code @ 0..=6 => Shape::from_code(code as u8),
        _ => None,
    }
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
            shape: community_shape(&b["filterType"])?,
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
    fn new_filter_shapes_roundtrip_and_xml_header_uses_btr13() {
        let profile = Profile {
            preamp: -10,
            bands: vec![
                Band {
                    hz: 1000,
                    gain: 0,
                    q: 70,
                    shape: Shape::BandPass,
                },
                Band {
                    hz: 200,
                    gain: 0,
                    q: 70,
                    shape: Shape::LowPass,
                },
                Band {
                    hz: 8000,
                    gain: 0,
                    q: 70,
                    shape: Shape::HighPass,
                },
                Band {
                    hz: 3000,
                    gain: 0,
                    q: 70,
                    shape: Shape::AllPass,
                },
            ],
        };
        let text = text(&profile);
        assert!(text.contains("Filter 1: ON BP Fc 1000 Hz Q 0.70"));
        assert!(text.contains("Filter 3: ON HP Fc 8000 Hz Q 0.70"));
        assert_eq!(parse(text.as_bytes()).unwrap(), profile);
        let document = xml(&profile, "BTR13");
        assert!(document.contains("model=\"FIIO BTR13\" version=\"0.0.1\""));
        assert!(document.contains("<param name=\"type\">3</param>"));
        assert_eq!(parse(document.as_bytes()).unwrap(), profile);
        assert!(xml(&sample(), "BTR17").contains("model=\"FIIO BTR17\""));
        assert_eq!(parse(xml(&sample(), "BTR17").as_bytes()).unwrap(), sample());
    }

    #[test]
    fn apo_text_accepts_new_filter_aliases_and_q_only_lines() {
        let apo = "Preamp: 0 dB\nFilter 1: ON LPQ Fc 1000 Hz Q 0.70\nFilter 2: ON BP Fc 500 Hz Gain 1.0 dB Q 2.00\nFilter 3: ON APQ Fc 2000 Hz Q 1.00\n";
        let profile = parse(apo.as_bytes()).unwrap();
        assert_eq!(profile.bands[0].shape, Shape::LowPass);
        assert_eq!(profile.bands[0].gain, 0);
        assert_eq!(profile.bands[1].shape, Shape::BandPass);
        assert_eq!(profile.bands[1].gain, 10);
        assert_eq!(profile.bands[2].shape, Shape::AllPass);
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
        // OpenSSL encrypted valid JSON ending in whitespace that is not valid PKCS#7 padding.
        assert!(
            community_response(
                &json!({"code": 200, "data": "yJw1JIxkmjfe4e72i0MHaA=="}),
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

    fn community_record() -> Value {
        // Source and MIT license for the adapted AutoEq profile are in testdata/autoeq-license.txt.
        json!({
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
        })
    }

    const APO: &str = include_str!("testdata/edition-xs-apo.txt");
    const CONTROL: &str = include_str!("testdata/edition-xs-control.xml");

    fn control_with_type(token: &str) -> String {
        CONTROL.replacen("name=\"type\">1<", &format!("name=\"type\">{token}<"), 1)
    }

    // Profile import contract: each source opts into its own spellings of the seven shapes.
    #[test]
    fn filter_inputs_preserve_shape_gain_and_export_style() {
        use Shape::*;
        let mut record = community_record();
        for (code, shape, names, requires_gain) in [
            (0, Peak, "PK", true),
            (1, LowShelf, "LSC LS LSQ", true),
            (2, HighShelf, "HSC HS HSQ", true),
            (3, BandPass, "BP BPQ", false),
            (4, LowPass, "LP LPQ", false),
            (5, HighPass, "HP HPQ", false),
            (6, AllPass, "AP APQ", false),
        ] {
            record["eqParamsJson"][0]["filterType"] = json!(code);
            let Locator::Community(expected) = community_entry(&record).unwrap().locator else {
                panic!("expected a local Community profile");
            };
            assert_eq!(expected.bands[0].shape, shape);
            assert_eq!(expected.bands[0].gain, 58);
            let fresh = xml(&expected, "Edition XS");
            assert!(fresh.contains(&format!(
                "<eq index=\"0\"><param name=\"type\">{code}</param>"
            )));
            assert_eq!(parse(fresh.as_bytes()).unwrap(), expected);

            let digit = code.to_string();
            for token in names.split_whitespace().chain([digit.as_str()]) {
                record["eqParamsJson"][0]["filterType"] = json!(token);
                assert!(community_entry(&record).is_none(), "{token}");

                let apo = APO.replacen("LSC", token, 1);
                let profile = parse(apo.as_bytes()).unwrap();
                assert_eq!(profile, expected, "{token}");
                let without_gain = apo.replacen("Gain 5.8 dB ", "", 1);
                assert_eq!(
                    parse(without_gain.as_bytes()).is_err(),
                    requires_gain,
                    "{token}"
                );
                let mut exported = profile.clone();
                if !requires_gain {
                    exported.bands[0].gain = 0;
                }
                assert_eq!(parse(text(&profile).as_bytes()).unwrap(), exported);

                let source = control_with_type(token);
                let imported = import(source.as_bytes()).unwrap();
                assert_eq!(imported.profile, expected, "{token}");
                let document = imported.control.unwrap();
                assert_eq!(document.export(&expected, None).unwrap(), source.as_bytes());
                let mut edited = imported.profile;
                let (replacement, numeric, named) = if shape == Peak {
                    (LowShelf, "1", "LSC")
                } else {
                    (Peak, "0", "PK")
                };
                edited.bands[0].shape = replacement;
                let bytes = document.export(&edited, None).unwrap();
                let spelling = if token == digit { numeric } else { named };
                assert_eq!(bytes, control_with_type(spelling).as_bytes());
                assert_eq!(parse(&bytes).unwrap(), edited);
            }
        }
    }

    // The file formats require exact tokens, while Community requires a JSON integer.
    #[test]
    fn filter_inputs_reject_unknown_and_coerced_codes() {
        for token in ["PEQ", "pk", "7", "01", "+1", "1.0", "256"] {
            let apo = APO.replacen("LSC", token, 1);
            assert!(
                matches!(import(apo.as_bytes()), Err(ImportError::Text(_))),
                "{token}"
            );
            assert!(
                matches!(
                    import(control_with_type(token).as_bytes()),
                    Err(ImportError::Xml(_))
                ),
                "{token}"
            );
        }
        let mut record = community_record();
        for invalid in [
            json!(-1),
            json!(1.0),
            json!(1.5),
            json!(7),
            json!(256),
            json!(u64::MAX),
        ] {
            record["eqParamsJson"][0]["filterType"] = invalid.clone();
            assert!(community_entry(&record).is_none(), "{invalid}");
        }
    }

    #[tokio::test]
    async fn community_catalog_modes_preview_and_reject_bad_responses() {
        let record = community_record();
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
