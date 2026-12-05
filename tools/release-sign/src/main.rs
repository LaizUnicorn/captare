//! ML-DSA-65 (FIPS 204) half of Captare's release signature. The Ed25519 half is made
//! with openssl in CI; the updater requires both, so a release is safe as long as either
//! scheme holds (post-quantum and classical).
//!
//! release-sign keygen SEED_OUT        new key: 32-byte seed (hex) to SEED_OUT, public key (hex) to stdout
//! release-sign public SEED            public key (hex) of SEED
//! release-sign sign SEED FILE         signature (hex) of FILE
//! release-sign verify PUB FILE SIG    exit 0 only if SIG (hex file) is PUB's (hex file) signature of FILE

use aws_lc_rs::rand::{SecureRandom as _, SystemRandom};
use aws_lc_rs::signature::{KeyPair as _, ML_DSA_65, ML_DSA_65_SIGNING, PqdsaKeyPair, UnparsedPublicKey};
use std::process::ExitCode;

fn read_hex(path: &str) -> Result<Vec<u8>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    hex::decode(text.split_whitespace().collect::<String>()).map_err(|e| format!("{path}: {e}"))
}

fn key(seed_path: &str) -> Result<PqdsaKeyPair, String> {
    PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &read_hex(seed_path)?).map_err(|e| format!("{seed_path}: not an ML-DSA-65 seed ({e})"))
}

fn public_hex(k: &PqdsaKeyPair) -> Result<String, String> {
    Ok(hex::encode(k.public_key().as_ref()))
}

fn run(args: &[String]) -> Result<(), String> {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["keygen", out] => {
            let mut seed = [0u8; 32];
            SystemRandom::new().fill(&mut seed).map_err(|_| "no randomness")?;
            let k = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &seed).map_err(|e| e.to_string())?;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            std::io::Write::write_all(&mut opts.open(out).map_err(|e| format!("{out}: {e}"))?, format!("{}\n", hex::encode(seed)).as_bytes()).map_err(|e| e.to_string())?;
            println!("{}", public_hex(&k)?);
        }
        ["public", seed] => println!("{}", public_hex(&key(seed)?)?),
        ["sign", seed, file] => {
            let k = key(seed)?;
            let msg = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
            let mut sig = vec![0u8; ML_DSA_65_SIGNING.signature_len()];
            let n = k.sign(&msg, &mut sig).map_err(|_| "signing failed")?;
            println!("{}", hex::encode(&sig[..n]));
        }
        ["verify", public, file, sig] => {
            let msg = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
            UnparsedPublicKey::new(&ML_DSA_65, read_hex(public)?).verify(&msg, &read_hex(sig)?).map_err(|_| "signature does NOT verify")?;
            eprintln!("ML-DSA-65 signature OK");
        }
        _ => return Err("usage: release-sign keygen SEED_OUT | public SEED | sign SEED FILE | verify PUB FILE SIG".into()),
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("release-sign: {e}");
            ExitCode::FAILURE
        }
    }
}
