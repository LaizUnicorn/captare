//! MEGA. Files are encrypted here before they are sent; the key is only in the link (after
//! the `#`, which browsers don't send) and, encrypted with the account's key, in the account.
//!
//! The protocol is MEGA's own: every request is one JSON command, answered with a value or a
//! negative error number.

use aes::Aes128;
use aes::cipher::{Block, BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};
use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use captare_core::config::Secrets;
use captare_core::logs::hide_values;
use num_bigint::BigUint;
use rand::Rng;
use serde_json::{Value, json};

use super::need;
use crate::FieldKind::*;
use crate::http::{Body, Monitor, Request, pct, snippet};
use crate::remote::{Done, Remote, RemoteAction};
use crate::transfer::pause;
use crate::{Category, DataKind, Refused, SettingField, UploadContext, UploadData, UploadResult, Uploader, has_fields};

pub struct Mega;

type Key = [u8; 16];

/// All folders of an account are listed at once.
const MAX_LIST: u64 = 256 << 20;
/// Sent in one request, at least (the last one: what is left).
const SEND: usize = 4 << 20;

// ------------------------------------------------------------------------------ numbers

fn b64(b: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(b)
}

fn unb64(s: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).context("MEGA sent something that can't be read")
}

fn key(b: &[u8]) -> Result<Key> {
    b.try_into().map_err(|_| anyhow!("MEGA sent a key of {} bytes", b.len()))
}

fn cipher(k: &Key) -> Aes128 {
    Aes128::new(GenericArray::from_slice(k))
}

fn encrypt(c: &Aes128, block: &mut Key) {
    c.encrypt_block(GenericArray::from_mut_slice(block));
}

fn xor(a: &mut Key, b: &[u8]) {
    a.iter_mut().zip(b).for_each(|(a, b)| *a ^= b);
}

/// Whole blocks, each on its own (keys only).
fn ecb(k: &Key, data: &[u8], decrypt: bool) -> Result<Vec<u8>> {
    if data.is_empty() || !data.len().is_multiple_of(16) {
        bail!("MEGA sent a key of {} bytes", data.len());
    }
    let (c, mut out) = (cipher(k), data.to_vec());
    for b in out.as_chunks_mut::<16>().0 {
        let b = GenericArray::from_mut_slice(b);
        if decrypt { c.decrypt_block(b) } else { c.encrypt_block(b) }
    }
    Ok(out)
}

/// The name of a file or folder, encrypted with its key.
fn attributes(name: &str, k: &Key) -> Vec<u8> {
    let mut data = format!("MEGA{}", json!({ "n": name })).into_bytes();
    data.resize(data.len().next_multiple_of(16), 0);
    let (c, mut last) = (cipher(k), Key::default());
    for b in data.as_chunks_mut::<16>().0 {
        xor(&mut last, b);
        encrypt(&c, &mut last);
        *b = last;
    }
    data
}

fn name_in(attributes: &[u8], k: &Key) -> Option<String> {
    let (c, mut last, mut out) = (cipher(k), Key::default(), Vec::new());
    for b in attributes.as_chunks::<16>().0 {
        let mut p: Key = *b;
        c.decrypt_block(GenericArray::from_mut_slice(&mut p));
        xor(&mut p, &last);
        out.extend(p);
        last = *b;
    }
    let text = String::from_utf8(out).ok()?;
    let v: Value = serde_json::from_str(text.trim_end_matches('\0').strip_prefix("MEGA")?).ok()?;
    v["n"].as_str().map(str::to_string)
}

/// A number with its length in bits before it. Takes it off `b`.
fn number(b: &mut &[u8]) -> Result<BigUint> {
    let bad = || anyhow!("MEGA sent a number that can't be read");
    let (len, rest) = b.split_first_chunk::<2>().ok_or_else(bad)?;
    let (n, rest) = rest.split_at_checked((u16::from_be_bytes(*len) as usize).div_ceil(8)).ok_or_else(bad)?;
    *b = rest;
    Ok(BigUint::from_bytes_be(n))
}

/// The session id is sent encrypted with the account's RSA key.
fn session_id(encrypted: &str, private_key: &str, master: &Key) -> Result<String> {
    let mut k = unb64(private_key)?;
    k.resize(k.len().next_multiple_of(16), 0);
    let k = ecb(master, &k, true)?;
    let mut k = k.as_slice();
    let (p, q, d) = (number(&mut k)?, number(&mut k)?, number(&mut k)?);
    let n = p * q;
    if n == BigUint::ZERO {
        bail!("MEGA sent a key that can't be used");
    }
    let bytes = number(&mut unb64(encrypted)?.as_slice())?.modpow(&d, &n).to_bytes_be();
    let width = (n.bits() as usize).div_ceil(8);
    let mut id = vec![0u8; width.saturating_sub(bytes.len())];
    id.extend_from_slice(&bytes);
    Ok(b64(id.get(..43).context("MEGA sent a session that can't be read")?))
}

/// The key that opens the account's own key, and the proof of the password that is sent
/// (never the password).
fn password_keys(email: &str, password: &str, version: i64, salt: &str) -> Result<(Key, String)> {
    match version {
        2 => {
            let mut out = [0u8; 32];
            pbkdf2::pbkdf2_hmac::<sha2::Sha512>(password.as_bytes(), &unb64(salt)?, 100_000, &mut out);
            Ok((key(&out[..16])?, b64(&out[16..])))
        }
        // Accounts from before 2018 that never changed their password.
        1 => {
            let mut k: Key = [0x93, 0xC4, 0x67, 0xE3, 0x7D, 0xB0, 0xC7, 0xA4, 0xD1, 0xBE, 0x3F, 0x81, 0x01, 0x52, 0xCB, 0x56];
            let parts: Vec<Aes128> = password
                .as_bytes()
                .chunks(16)
                .map(|c| {
                    let mut part = Key::default();
                    part[..c.len()].copy_from_slice(c);
                    cipher(&part)
                })
                .collect();
            for _ in 0..0x10000 {
                parts.iter().for_each(|c| encrypt(c, &mut k));
            }
            let mut hash = Key::default();
            email.to_lowercase().as_bytes().chunks(16).for_each(|c| xor(&mut hash, c));
            let c = cipher(&k);
            for _ in 0..0x4000 {
                encrypt(&c, &mut hash);
            }
            Ok((k, b64(&[&hash[..4], &hash[8..12]].concat())))
        }
        v => bail!(Refused(format!("this kind of MEGA account ({v}) is not known to Captare"))),
    }
}

/// The work MEGA asks for before it answers someone it doesn't know: a number that gives a
/// small enough hash.
fn proof_of_work(challenge: &str, cancel: &dyn Fn() -> Result<()>) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut parts = challenge.split(':');
    let (Some("1"), Some(easiness), Some(_), Some(token)) = (parts.next(), parts.next().and_then(|e| e.parse::<u8>().ok()), parts.next(), parts.next()) else {
        bail!("MEGA asked for a proof that Captare doesn't know");
    };
    let raw = unb64(token)?;
    if raw.len() != 48 {
        bail!("MEGA asked for a proof that Captare doesn't know");
    }
    let easiness = easiness as u32;
    let limit = (((easiness & 63) << 1) + 1) << ((easiness >> 6) * 7 + 3);
    let rest = raw.repeat(262_144);
    for n in 0u32..=u32::MAX {
        cancel()?;
        let mut h = Sha256::new();
        h.update(n.to_be_bytes());
        h.update(&rest);
        let h = h.finalize();
        if u32::from_be_bytes([h[0], h[1], h[2], h[3]]) <= limit {
            return Ok(format!("1:{token}:{}", b64(&n.to_be_bytes())));
        }
    }
    bail!("MEGA's proof was not found")
}

/// Encrypts a file from its start to its end, and sums it up on the way.
struct FileCipher {
    key: Key,
    nonce: [u8; 8],
    aes: Aes128,
    block: u64,
    sum: Key,
}

impl FileCipher {
    fn new(key: Key, nonce: [u8; 8]) -> FileCipher {
        FileCipher { aes: cipher(&key), key, nonce, block: 0, sum: Key::default() }
    }

    /// The next chunk (see [`chunk_len`]).
    fn chunk(&mut self, data: &mut [u8]) {
        let mut sum = Key::default();
        sum[..8].copy_from_slice(&self.nonce);
        sum[8..].copy_from_slice(&self.nonce);
        // Many blocks at a time: the processor does them side by side.
        const MANY: usize = 64;
        let mut pads: [Block<Aes128>; MANY] = [Block::<Aes128>::default(); MANY];
        for part in data.chunks_mut(16 * MANY) {
            let n = part.len().div_ceil(16);
            for p in &mut pads[..n] {
                p[..8].copy_from_slice(&self.nonce);
                p[8..].copy_from_slice(&self.block.to_be_bytes());
                self.block += 1;
            }
            self.aes.encrypt_blocks(&mut pads[..n]);
            for (b, pad) in part.chunks_mut(16).zip(&pads) {
                xor(&mut sum, b);
                encrypt(&self.aes, &mut sum);
                b.iter_mut().zip(pad).for_each(|(b, p)| *b ^= p);
            }
        }
        xor(&mut self.sum, &sum);
        encrypt(&self.aes, &mut self.sum);
    }

    /// The key of the whole file: how to decrypt it, and its sum to check it with.
    fn file_key(&self) -> [u8; 32] {
        let s = &self.sum;
        let mut end = [0u8; 16];
        end[..8].copy_from_slice(&self.nonce);
        for i in 0..4 {
            end[8 + i] = s[i] ^ s[4 + i];
            end[12 + i] = s[8 + i] ^ s[12 + i];
        }
        let mut out = [0u8; 32];
        out[..16].copy_from_slice(&self.key);
        out[16..].copy_from_slice(&end);
        (0..16).for_each(|i| out[i] ^= end[i]);
        out
    }
}

/// How long chunk `n` of a file is: 128 KB, 256 KB and so on up to 1 MB.
fn chunk_len(n: usize) -> usize {
    (n + 1).min(8) << 17
}

// ------------------------------------------------------------------------------ the service

/// An error number of MEGA.
#[derive(Debug, PartialEq)]
struct Code(i64);

impl std::error::Error for Code {}
impl std::fmt::Display for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let what = match self.0 {
            -3 => "is busy, try again later",
            -4 | -6 => "got too many requests, try again later",
            -9 => "does not have this (any more)",
            -11 => "does not allow this",
            -14 => "could not decrypt this",
            -15 => "ended the session",
            -16 => "blocked this account",
            -17 | -24 => "has no room or transfer volume left for this account",
            -18 => "is not available for a moment, try again later",
            -26 => "asks for the two-factor code",
            _ => return write!(f, "MEGA answered with error {}", self.0),
        };
        write!(f, "MEGA {what} (error {})", self.0)
    }
}

fn code(e: &anyhow::Error) -> i64 {
    e.downcast_ref::<Code>().map_or(0, |c| c.0)
}

struct Account<'a> {
    ctx: &'a UploadContext<'a>,
    session: String,
    master: Key,
    id: std::cell::Cell<u32>,
}

/// Where uploads go, and the Rubbish Bin.
#[derive(Debug, Clone, PartialEq)]
struct Places {
    folder: String,
    rubbish: String,
}

impl<'a> Account<'a> {
    fn new(ctx: &'a UploadContext<'a>, session: &str, master: Key) -> Account<'a> {
        Account { ctx, session: session.to_string(), master, id: std::cell::Cell::new(rand::rng().random_range(0..1 << 30)) }
    }

    /// Do `command`. Its answer, or the error [`Code`].
    fn call(&self, command: Value) -> Result<Value> {
        let what = command["a"].as_str().unwrap_or_default().to_string();
        let (mut tries, mut proof) = (0, None);
        loop {
            self.ctx.check_cancel()?;
            self.id.set(self.id.get() + 1);
            let mut url = format!("{}/cs?id={}", self.ctx.api("https://g.api.mega.co.nz"), self.id.get());
            if !self.session.is_empty() {
                url.push_str(&format!("&sid={}", pct(&self.session)));
            }
            let mut req = Request::post(url).json(&json!([command])).up_to(MAX_LIST);
            if let Some(p) = &proof {
                req = req.header("X-Hashcash", p);
            }
            let r = self.ctx.send(req)?;
            if r.status == 402 && proof.is_none() {
                log::debug!("mega: a proof of work is asked for");
                let asked = r.header("X-Hashcash").context("MEGA asked for a proof without saying which")?;
                proof = Some(proof_of_work(asked, &|| self.ctx.check_cancel())?);
                continue;
            }
            let r = r.error_for_status()?;
            let v = match r.json()? {
                Value::Array(mut a) if !a.is_empty() => a.swap_remove(0),
                v => v,
            };
            let Some(c) = v.as_i64().filter(|c| *c < 0) else { return Ok(v) };
            // Nothing was done yet: the same again a little later.
            if matches!(c, -3 | -4 | -6 | -18) && tries < self.ctx.settings.retries.max(3) {
                tries += 1;
                log::debug!("mega: {what:?} was put off (error {c}), trying again ({tries})");
                pause(tries, self.ctx.cancel)?;
                continue;
            }
            return Err(anyhow!(Code(c)));
        }
    }

    /// The folder at `path`, made where it is missing, and the Rubbish Bin.
    fn places(&self, path: &[String]) -> Result<Places> {
        let list = self.call(json!({"a": "f", "c": 1}))?;
        let nodes = list["f"].as_array().context("MEGA sent no list of folders")?;
        let of_type = |t: i64| nodes.iter().find(|n| n["t"].as_i64() == Some(t)).and_then(|n| n["h"].as_str()).map(str::to_string);
        let mut folder = of_type(2).context("MEGA sent no Cloud Drive")?;
        for name in path {
            let there = nodes.iter().find(|n| n["t"].as_i64() == Some(1) && n["p"].as_str() == Some(&folder) && self.name(n).as_deref() == Some(name));
            folder = match there.and_then(|n| n["h"].as_str()) {
                Some(h) => h.to_string(),
                None => {
                    let k: Key = rand::rng().random();
                    let h = self.add(&folder, json!({"h": "xxxxxxxx", "t": 1, "a": b64(&attributes(name, &k)), "k": b64(&ecb(&self.master, &k, false)?)}))?;
                    log::debug!("mega: made the folder {name:?}");
                    h
                }
            };
        }
        Ok(Places { folder, rubbish: of_type(4).unwrap_or_default() })
    }

    /// The name of a folder of this account.
    fn name(&self, node: &Value) -> Option<String> {
        let (a, keys) = (unb64(node["a"].as_str()?).ok()?, node["k"].as_str()?);
        // "owner:key", one for each way it is shared.
        keys.split('/').find_map(|k| {
            let k = unb64(k.rsplit(':').next()?).ok()?;
            name_in(&a, &key(&ecb(&self.master, &k, true).ok()?).ok()?)
        })
    }

    /// Put a new file or folder into `folder`; its handle.
    fn add(&self, folder: &str, node: Value) -> Result<String> {
        let r = self.call(json!({"a": "p", "t": folder, "n": [node]}))?;
        r["f"][0]["h"].as_str().map(str::to_string).with_context(|| format!("MEGA did not say where the file is: {}", snippet(&r.to_string())))
    }

    /// Send `data` encrypted; what MEGA calls it until it has a place, and its key.
    fn send(&self, data: &UploadData) -> Result<(String, [u8; 32])> {
        let ctx = self.ctx;
        let total = data.len().unwrap_or(0);
        let stamp = data.stamp()?;
        let r = self.call(json!({"a": "u", "ssl": 2, "v": 3, "s": total}))?;
        let url = r["p"].as_str().context("MEGA gave no place to upload to")?.trim_end_matches('/').to_string();
        hide_values(url.rsplit('/').next());
        let mut cipher = FileCipher::new(rand::rng().random(), rand::rng().random());
        let (mut off, mut n) = (0u64, 0);
        loop {
            // Whole chunks only.
            let first = n;
            let mut len = 0;
            while len < SEND && off + (len as u64) < total {
                len += chunk_len(n);
                n += 1;
            }
            let mut part = if total == 0 { Vec::new() } else { data.range(off, len as u64)? };
            data.unchanged_since(stamp)?;
            let mut rest = part.as_mut_slice();
            for c in first..n {
                let (chunk, more) = rest.split_at_mut(chunk_len(c).min(rest.len()));
                cipher.chunk(chunk);
                rest = more;
            }
            let size = part.len() as u64;
            let mut tries = 0;
            let answer = loop {
                ctx.check_cancel()?;
                let progress = |sent: u64, _: u64| (ctx.progress)(off + sent.min(size), total);
                let req = Request::post(format!("{url}/{off}")).header("Content-Type", "application/octet-stream").body(Body::Bytes(part.clone()));
                let e = match ctx.http()?.send(req, &Monitor { progress: &progress, cancel: ctx.cancel }).and_then(|r| r.error_for_status()) {
                    Ok(r) => match r.body.trim().parse::<i64>() {
                        Ok(c) if c < 0 => anyhow!(Code(c)),
                        _ => break r,
                    },
                    Err(e) => e,
                };
                if tries >= ctx.settings.retries || !crate::is_retryable(&e) {
                    return Err(e);
                }
                tries += 1;
                log::warn!("mega: the part at {off} failed, trying again ({tries}/{}): {e:#}", ctx.settings.retries);
                pause(tries, ctx.cancel)?;
            };
            off += size;
            (ctx.progress)(off, total);
            if off >= total {
                let token = answer.bytes();
                if token.len() != 36 {
                    bail!("MEGA did not confirm the upload ({} bytes): {}", token.len(), snippet(&answer.body));
                }
                return Ok((b64(token), cipher.file_key()));
            }
        }
    }
}

fn sign_in<'a>(ctx: &'a UploadContext<'a>, updated: &mut Vec<(String, String)>) -> Result<Account<'a>> {
    let email = ctx.opt("email").trim().to_string();
    let password = need(ctx.secret("mega", "password"), "MEGA password")?;
    let mut a = Account::new(ctx, "", Key::default());
    let refused = |e: anyhow::Error| match code(&e) {
        // Trying again would only get the account blocked.
        -9 => anyhow!(Refused("MEGA does not know this email and password".into())),
        -26 => anyhow!(Refused("MEGA asks for your two-factor code: enter the current one in this destination's settings".into())),
        -5 | -2 if !ctx.opt("code").trim().is_empty() => anyhow!(Refused("MEGA did not accept the two-factor code: enter the current one".into())),
        0 => e,
        _ => anyhow!(Refused(format!("{e:#}"))),
    };
    let about = a.call(json!({"a": "us0", "user": email})).map_err(refused)?;
    let version = about["v"].as_i64().context("MEGA's sign-in answer has no version")?;
    let (k, proof) = password_keys(&email, password, version, about["s"].as_str().unwrap_or_default())?;
    let mut ask = json!({"a": "us", "user": email, "uh": proof});
    if !ctx.opt("code").trim().is_empty() {
        ask["mfa"] = ctx.opt("code").split_whitespace().collect::<String>().into();
    }
    let r = a.call(ask).map_err(refused)?;
    let text = |k: &str| r[k].as_str().with_context(|| format!("MEGA's sign-in answer has no {k:?}"));
    a.master = key(&ecb(&k, &unb64(text("k")?)?, true)?)?;
    a.session = session_id(text("csid")?, text("privk")?, &a.master)?;
    let remembered = format!("{}.{}", a.session, b64(&a.master));
    hide_values([a.session.as_str(), remembered.as_str()]);
    log::debug!("mega: signed in");
    updated.push(("mega.login".into(), super::login_mark(&remembered, &[&email, password])));
    updated.push(("mega.session".into(), remembered));
    Ok(a)
}

/// The remembered session, unless the email or password was changed since.
fn remembered<'a>(ctx: &'a UploadContext<'a>) -> Option<Account<'a>> {
    let s = ctx.secret("mega", "session")?;
    let (email, password) = (ctx.opt("email"), ctx.secret("mega", "password").unwrap_or_default());
    if super::from_other_login(ctx.secret("mega", "login"), s, &[email.trim(), password]) {
        return None;
    }
    let (session, master) = s.split_once('.')?;
    hide_values([session, s]);
    Some(Account::new(ctx, session, key(&unb64(master).ok()?).ok()?))
}

/// `f` with the remembered session, or a new one where there is none or it has ended.
fn signed_in<'a, R>(ctx: &'a UploadContext<'a>, updated: &mut Vec<(String, String)>, f: impl Fn(&Account, &mut Vec<(String, String)>) -> Result<R>) -> Result<R> {
    if let Some(a) = remembered(ctx) {
        match f(&a, updated) {
            Err(e) if code(&e) == -15 => log::debug!("mega: the remembered session has ended, signing in again"),
            r => return r,
        }
    }
    let a = sign_in(ctx, updated)?;
    f(&a, updated)
}

fn folder(ctx: &UploadContext) -> Vec<String> {
    super::ftp::remote_segments(&ctx.opt_explicit("path", "Captare"), "")
}

/// Where uploads go. Looked up once: the list of a large account is long.
fn places(a: &Account, updated: &mut Vec<(String, String)>, again: bool) -> Result<Places> {
    let path = folder(a.ctx);
    // For this account and folder.
    let mark = super::login_mark("", &[a.ctx.opt("email").trim(), &path.join("/")]);
    let known = a.ctx.secret("mega", "places").filter(|_| !again).and_then(|p| {
        let mut p = p.split(' ');
        (p.next() == Some(&mark)).then(|| Some(Places { folder: p.next()?.into(), rubbish: p.next()?.into() }))?
    });
    if let Some(p) = known {
        return Ok(p);
    }
    let p = a.places(&path)?;
    updated.push(("mega.places".into(), format!("{mark} {} {}", p.folder, p.rubbish)));
    Ok(p)
}

impl Uploader for Mega {
    fn id(&self) -> String {
        "mega".into()
    }
    fn name(&self) -> String {
        "MEGA".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Image, DataKind::File, DataKind::Text]
    }
    fn category(&self) -> Category {
        Category::Cloud
    }
    fn help_url(&self) -> Option<&'static str> {
        Some("https://mega.io/")
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("email", "Email", Text),
            SettingField::new("password", "Password", Secret).help("Stays on this computer; MEGA gets a proof made from it"),
            SettingField::new("code", "Two-Factor Code", Text).help("Only if your account uses one, for the first upload. The sign-in is remembered after that"),
            SettingField::new("path", "Folder", Text).default("Captare").help("Made if it is missing. Empty: the top of the Cloud Drive"),
            SettingField::new("share", "Create a Link", Bool).default("true").help("Anyone with the link can open the file. Off: it is only in your account"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("mega", o, s, &["password"], &["email"])
    }

    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let mut updated = vec![];
        let r = signed_in(ctx, &mut updated, |a, updated| {
            // Before the file is sent: a session that has ended is noticed here.
            let mut at = places(a, updated, false)?;
            let (token, k) = a.send(data)?;
            let own: Key = key(&k[..16])?;
            let own: Key = std::array::from_fn(|i| own[i] ^ k[16 + i]);
            let node = json!({"h": token, "t": 0, "a": b64(&attributes(data.name(), &own)), "k": b64(&ecb(&a.master, &k, false)?)});
            let handle = match a.add(&at.folder, node.clone()) {
                // The folder was deleted since it was looked up.
                Err(e) if matches!(code(&e), -9 | -11) => {
                    at = places(a, updated, true)?;
                    a.add(&at.folder, node)
                }
                r => r,
            }?;
            let mut res = UploadResult { host: "MEGA".into(), remote_name: Some(data.name().to_string()), ..Default::default() };
            res.handle = crate::remote::handle([("node", Some(handle.clone()))]);
            if ctx.opt_bool("share", true) {
                match a.call(json!({"a": "l", "n": handle})).and_then(|v| v.as_str().map(str::to_string).context("no link was sent")) {
                    Ok(public) => res.url = Some(format!("https://mega.nz/file/{public}#{}", b64(&k))),
                    Err(e) => res.warn("The file is in your MEGA account, but has no link", &e),
                }
            }
            Ok(res)
        });
        match r {
            Ok(mut r) => {
                r.updated_secrets = updated;
                Ok(r)
            }
            Err(e) => {
                if !updated.is_empty() {
                    crate::browse::queue_updated_secrets(updated);
                }
                Err(e)
            }
        }
    }

    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        match r.get("node") {
            Some(_) if r.url.is_some() => vec![RemoteAction::Delete, RemoteAction::StopSharing],
            Some(_) => vec![RemoteAction::Delete],
            None => vec![],
        }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, action: RemoteAction) -> Result<Done> {
        let node = r.need("node")?;
        let gone = |r: Result<Value>| match r {
            Err(e) if code(&e) == -9 => {
                log::debug!("mega: already gone");
                Ok(())
            }
            r => r.map(|_| ()),
        };
        let mut updated = vec![];
        let r = signed_in(ctx, &mut updated, |a, updated| {
            gone(a.call(json!({"a": "l", "n": node, "d": 1})))?;
            if action == RemoteAction::Delete {
                // To the Rubbish Bin, where it can be brought back from.
                let bin = places(a, updated, false)?.rubbish;
                if bin.is_empty() {
                    bail!("MEGA sent no Rubbish Bin");
                }
                gone(a.call(json!({"a": "m", "n": node, "t": bin})))?;
            }
            Ok(Done::Done)
        });
        if !updated.is_empty() {
            crate::browse::queue_updated_secrets(updated);
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{Env, Received, Reply, serve};

    /// The other direction, as MEGA's own apps read a file.
    fn open(link_key: &[u8], sent: &[u8]) -> Vec<u8> {
        let own: Key = std::array::from_fn(|i| link_key[i] ^ link_key[16 + i]);
        let nonce: [u8; 8] = link_key[16..24].try_into().unwrap();
        // Decrypting is the same as encrypting; the sum is made of the plain bytes.
        let (mut plain, mut n) = (sent.to_vec(), 0);
        let mut c = FileCipher::new(own, nonce);
        let mut rest = plain.as_mut_slice();
        while !rest.is_empty() {
            let (a, b) = rest.split_at_mut(chunk_len(n).min(rest.len()));
            c.chunk(a);
            (rest, n) = (b, n + 1);
        }
        let (mut check, mut again, mut n) = (FileCipher::new(own, nonce), plain.clone(), 0);
        let mut rest = again.as_mut_slice();
        while !rest.is_empty() {
            let (a, b) = rest.split_at_mut(chunk_len(n).min(rest.len()));
            check.chunk(a);
            (rest, n) = (b, n + 1);
        }
        assert_eq!(check.file_key(), link_key, "the sum in the key fits the file");
        plain
    }

    #[test]
    fn known_blocks() {
        // AES-128 test vector of FIPS 197.
        let k: Key = std::array::from_fn(|i| i as u8);
        let plain: Vec<u8> = (0..16).map(|i| i * 0x11).collect();
        let c = ecb(&k, &plain, false).unwrap();
        assert_eq!(hex::encode(&c), "69c4e0d86a7b0430d8cdb78070b4c55a");
        assert_eq!(ecb(&k, &c, true).unwrap(), plain);
        assert!(ecb(&k, b"short", true).is_err() && ecb(&k, b"", true).is_err());
        let a = attributes("Bild ü \"1\".png", &k);
        assert_eq!((a.len() % 16, name_in(&a, &k).as_deref()), (0, Some("Bild ü \"1\".png")));
        assert_eq!(name_in(&a, &Key::default()), None);
    }

    #[test]
    fn chunks_grow_to_a_megabyte() {
        assert_eq!((0..10).map(|n| chunk_len(n) >> 10).collect::<Vec<_>>(), [128, 256, 384, 512, 640, 768, 896, 1024, 1024, 1024]);
    }

    #[test]
    fn a_session_is_decrypted() {
        // A small key: p, q and d with d * 65537 = 1 mod (p - 1)(q - 1).
        let mpi = |n: &BigUint| [&(n.bits() as u16).to_be_bytes()[..], &n.to_bytes_be()].concat();
        let two = BigUint::from(2u32);
        // Two Mersenne primes.
        let (p, q) = (two.pow(521) - 1u32, two.pow(607) - 1u32);
        let e = BigUint::from(65537u32);
        let d = e.modinv(&((&p - 1u32) * (&q - 1u32))).unwrap();
        let n = &p * &q;
        let width = (n.bits() as usize).div_ceil(8);
        let id: Vec<u8> = (1..=width as u8).collect();
        let sent = BigUint::from_bytes_be(&id).modpow(&e, &n);
        let master: Key = [7; 16];
        let mut k = [mpi(&p), mpi(&q), mpi(&d), mpi(&BigUint::from(1u32))].concat();
        k.resize(k.len().next_multiple_of(16), 0);
        let k = b64(&ecb(&master, &k, false).unwrap());
        assert_eq!(session_id(&b64(&mpi(&sent)), &k, &master).unwrap(), b64(&id[..43]));
        // Leading zero bytes in the modulus-sized decrypted block must be preserved.
        let mut id_zero = id.clone();
        id_zero[0] = 0;
        let sent_zero = BigUint::from_bytes_be(&id_zero).modpow(&e, &n);
        assert_eq!(session_id(&b64(&mpi(&sent_zero)), &k, &master).unwrap(), b64(&id_zero[..43]));
        assert!(session_id(&b64(&mpi(&sent)), &k, &[8; 16]).is_err() || session_id(&b64(&mpi(&sent)), &k, &[8; 16]).unwrap() != b64(&id[..43]));
        assert!(session_id("AA", &k, &master).is_err());
    }

    #[test]
    fn a_proof_is_found() {
        use sha2::Digest;
        let token = b64(&[3u8; 48]);
        let p = proof_of_work(&format!("1:255:1700000000:{token}"), &|| Ok(())).unwrap();
        let n = unb64(p.strip_prefix(&format!("1:{token}:")).unwrap()).unwrap();
        let h = sha2::Sha256::digest([&n[..], &[3u8; 48].repeat(262_144)].concat());
        assert!(u32::from_be_bytes([h[0], h[1], h[2], h[3]]) <= 127 << 24);
        assert!(proof_of_work("2:1:1:x", &|| Ok(())).is_err() && proof_of_work("1:1:1:AAAA", &|| Ok(())).is_err());
    }

    fn command(r: &Received) -> Value {
        serde_json::from_slice::<Value>(&r.body).unwrap_or_default()[0].take()
    }

    fn env(base: &str) -> Env {
        let mut e = Env::new();
        for (k, v) in [("api_base", base), ("email", "me@example.com"), ("path", "Captare/New")] {
            e.options.insert(k.into(), v.into());
        }
        e.secrets.set("mega.password", "pw");
        e
    }

    #[test]
    fn a_file_is_sent_encrypted() {
        let master: Key = [9; 16];
        let base = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
        let b = base.clone();
        let (url, rx) = serve(9, move |r| {
            if r.path.starts_with("/up/") {
                // The last part is confirmed with 36 bytes.
                return Reply::ok(if r.path == "/up/tok/0" { "" } else { "0123456789abcdef0123456789abcdef0123" });
            }
            let c = command(r);
            let k = |k: &Key| b64(&ecb(&[9; 16], k, false).unwrap());
            Reply::ok(&match c["a"].as_str().unwrap() {
                "f" => json!([{"f": [
                    {"h": "ROOT", "t": 2, "p": ""},
                    {"h": "BIN", "t": 4, "p": ""},
                    {"h": "OTHER", "t": 1, "p": "BIN", "a": b64(&attributes("Captare", &[1; 16])), "k": format!("me:{}", k(&[1; 16]))},
                    {"h": "CAPTARE", "t": 1, "p": "ROOT", "a": b64(&attributes("Captare", &[2; 16])), "k": format!("me:{}", k(&[2; 16]))},
                ]}]),
                "u" => json!([{"p": format!("{}/up/tok", b.get().unwrap())}]),
                "p" if c["n"][0]["t"] == 1 => json!([{"f": [{"h": "NEW"}]}]),
                "p" => json!([{"f": [{"h": "FILE"}]}]),
                "l" => json!(["PUBLIC"]),
                "m" => json!([-9]),
                _ => json!([-2]),
            }.to_string())
        });
        base.set(url.clone()).unwrap();
        let mut e = env(&url);
        e.secrets.set("mega.session", format!("SID.{}", b64(&master)));
        // Longer than one request.
        let file: Vec<u8> = (0..(5usize << 20) + 5).map(|i| (i % 251) as u8).collect();
        let data = UploadData::Bytes { data: std::sync::Arc::new(file.clone()), name: "a b.bin".into(), mime: "application/octet-stream".into() };
        let r = Mega.upload(&e.ctx(), &data).unwrap();
        let link = r.url.clone().unwrap();
        let k = unb64(link.strip_prefix("https://mega.nz/file/PUBLIC#").unwrap()).unwrap();
        let got: Vec<Received> = rx.try_iter().collect();
        assert_eq!(got.len(), 7, "list, folder, place, two parts, file, link");
        assert!(got[0].path.contains("&sid=SID"));
        let folder = command(&got[1]);
        assert_eq!((folder["t"].as_str(), folder["n"][0]["h"].as_str()), (Some("CAPTARE"), Some("xxxxxxxx")));
        assert_eq!(command(&got[2])["s"], file.len() as u64);
        assert_eq!((got[3].path.as_str(), got[3].body.len(), got[4].path.as_str()), ("/up/tok/0", 4608 << 10, "/up/tok/4718592"));
        assert_eq!(open(&k, &[&got[3].body[..], &got[4].body].concat()), file);
        let node = command(&got[5]);
        assert_eq!((node["t"].as_str(), node["n"][0]["h"].as_str()), (Some("NEW"), Some(b64(b"0123456789abcdef0123456789abcdef0123").as_str())));
        // The account can open it too.
        assert_eq!(ecb(&master, &unb64(node["n"][0]["k"].as_str().unwrap()).unwrap(), true).unwrap(), k);
        let own: Key = std::array::from_fn(|i| k[i] ^ k[16 + i]);
        assert_eq!(name_in(&unb64(node["n"][0]["a"].as_str().unwrap()).unwrap(), &own).as_deref(), Some("a b.bin"));
        // Deleting: the link first, then to the Rubbish Bin, without listing everything again.
        assert_eq!(r.updated_secrets.len(), 1);
        for (k, v) in &r.updated_secrets {
            e.secrets.set(k.clone(), v.clone());
        }
        let kept = Remote { url: r.url, handle: r.handle, ..Default::default() };
        assert_eq!(Mega.remote_actions(&kept).len(), 2);
        assert_eq!(Mega.remote_action(&e.ctx(), &kept, RemoteAction::Delete).unwrap(), Done::Done);
        let got: Vec<Value> = rx.try_iter().map(|r| command(&r)).collect();
        assert_eq!(got, [json!({"a": "l", "n": "FILE", "d": 1}), json!({"a": "m", "n": "FILE", "t": "BIN"})]);
    }

    #[test]
    fn a_wrong_password_is_not_tried_again() {
        let (url, rx) = serve(2, |r| Reply::ok(if command(r)["a"] == "us0" { r#"[{"v":2,"s":"AAECAwQFBgcICQoLDA0ODw"}]"# } else { "[-9]" }));
        let e = env(&url);
        let err = Mega.upload(&e.ctx(), &UploadData::Text { text: "x".into(), name: "x.txt".into() }).unwrap_err();
        assert!(crate::is_refused(&err) && !crate::is_retryable(&err), "{err:#}");
        let got: Vec<Received> = rx.try_iter().collect();
        assert_eq!(got.len(), 2);
        assert!(!String::from_utf8_lossy(&got[1].body).contains("\"pw\""), "the password is never sent");
        assert_eq!(unb64(command(&got[1])["uh"].as_str().unwrap()).unwrap().len(), 16);
    }

    #[test]
    fn keys_from_a_password() {
        let (k, proof) = password_keys("Me@Example.com", "pw", 1, "").unwrap();
        assert_eq!((k, proof.clone()), password_keys("me@example.com", "pw", 1, "").unwrap());
        assert_eq!(unb64(&proof).unwrap().len(), 8);
        assert_ne!(k, password_keys("me@example.com", "pX", 1, "").unwrap().0);
        assert!(password_keys("a", "b", 3, "").is_err());
    }
}
