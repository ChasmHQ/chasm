//! Foundry's `cast`, and the keystores it can read.

fn cast_command() -> std::process::Command {
    let mut command = std::process::Command::new("cast");
    command.stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    command
}

fn run_cast(args: &[String]) -> Result<String, String> {
    let output = cast_command()
        .args(args)
        .output()
        .map_err(|error| format!("cast not found: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if output.status.success() {
        Ok(if stdout.trim().is_empty() {
            stderr
        } else {
            stdout
        })
    } else {
        Err(if stderr.trim().is_empty() {
            stdout
        } else {
            stderr
        })
    }
}

pub fn split_args(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    for ch in raw.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                '[' | '(' => {
                    depth += 1;
                    current.push(ch);
                }
                ']' | ')' => {
                    depth -= 1;
                    current.push(ch);
                }
                c if c.is_whitespace() && depth == 0 => {
                    if !current.is_empty() {
                        out.push(current.clone());
                        current.clear();
                    }
                }
                c => current.push(c),
            },
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn extract_key(line: &str) -> Option<String> {
    line.split(|c: char| c.is_whitespace() || c == ':' || c == '"')
        .map(str::trim)
        .find(|token| {
            token.len() == 66
                && token.starts_with("0x")
                && token[2..].chars().all(|c| c.is_ascii_hexdigit())
        })
        .map(str::to_string)
}

pub fn cast_block_number(rpc: &str) -> Result<u64, String> {
    let out = run_cast(&["block-number".into(), "--rpc-url".into(), rpc.into()])?;
    out.trim()
        .parse::<u64>()
        .map_err(|_| format!("unexpected block-number output: {}", out.trim()))
}

#[cfg(test)]
pub fn cast_deploy_args(key: &str, creation: &[u8], value: &str) -> Result<Vec<String>, String> {
    if creation.is_empty() {
        return Err(
            "This contract has no creation bytecode (libraries and interfaces cannot be deployed)."
                .into(),
        );
    }
    let value = value.trim();
    if value.is_empty() {
        return Err("Deployment value is missing.".into());
    }
    // `cast send --create` is a subcommand. Flags after the bytecode are parsed as
    // its arguments, which is why `--value` must come before `--create`.
    Ok(vec![
        "send".into(),
        "--private-key".into(),
        key.into(),
        "--value".into(),
        value.into(),
        "--create".into(),
        format!("0x{}", ethers::utils::hex::encode(creation)),
    ])
}

pub fn cast_rpc(rpc: &str, method: &str, params: &[String]) -> Result<String, String> {
    let mut cmd: Vec<String> = vec!["rpc".into(), method.into()];
    cmd.extend(params.iter().cloned());
    cmd.push("--rpc-url".into());
    cmd.push(rpc.into());
    run_cast(&cmd)
}

pub fn validate_keystore_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Enter a keystore name.".into());
    }
    if name.len() > 64
        || name.contains("..")
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        return Err("Use a short name with letters, numbers, dashes, or underscores.".into());
    }
    Ok(name.to_string())
}

pub fn create_keystore(
    name: &str,
    password: &str,
    confirm: &str,
    imported_key: &str,
) -> Result<String, String> {
    let name = validate_keystore_name(name)?;
    if password.is_empty() {
        return Err("Enter a password for the new keystore.".into());
    }
    if password != confirm {
        return Err("The password and confirmation do not match.".into());
    }
    crate::desktop::keystore::validate_filename(&name)?;
    let store = crate::desktop::keystore::KeystoreStore::new(crate::desktop::keystore::default_root()?);
    let dir = store.ensure_directory()?;
    if dir.join(&name).exists() {
        return Err(format!("A keystore named {name} already exists."));
    }
    let imported = imported_key.trim();
    // Encrypt in-process: a password or key on a `cast` command line is
    // readable by any process of this user while it runs.
    let mut rng = rand::rngs::OsRng;
    let created = if imported.is_empty() {
        // The keypair comes from the OS CSPRNG. No key is returned to the UI.
        ethers::signers::LocalWallet::new_keystore(&dir, &mut rng, password, Some(&name)).map(drop)
    } else {
        address_from_private_key(imported)?;
        let secret = ethers::utils::hex::decode(imported.trim_start_matches("0x"))
            .map_err(|_| "The private key is not valid hex.".to_string())?;
        ethers::signers::LocalWallet::encrypt_keystore(&dir, &mut rng, secret, password, Some(&name))
            .map(drop)
    };
    created
        .map(|()| name)
        .map_err(|error| redact_keystore_secret(&format!("Keystore creation failed: {error}")))
}

pub(super) fn redact_keystore_secret(text: &str) -> String {
    let cleaned: Vec<&str> = text
        .lines()
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            !lower.contains("private") && extract_key(line).is_none()
        })
        .collect();
    let cleaned = cleaned.join("\n");
    if cleaned.trim().is_empty() {
        "Keystore creation failed.".into()
    } else {
        cleaned
    }
}

pub fn cast_unlock(name: &str, password: &str) -> Result<(String, String), String> {
    if name.is_empty() {
        return Err("Select a keystore first.".into());
    }
    let path =
        crate::desktop::keystore::KeystoreStore::new(crate::desktop::keystore::default_root()?).file_path(name)?;
    // Decrypt in-process so the password never appears on a command line.
    let wallet = ethers::signers::LocalWallet::decrypt_keystore(&path, password).map_err(|_| {
        "Could not unlock the keystore. Check the password and file permissions.".to_string()
    })?;
    use ethers::signers::Signer;
    let key = format!("0x{}", ethers::utils::hex::encode(wallet.signer().to_bytes()));
    Ok((key, format!("{:?}", wallet.address())))
}

pub(super) fn address_from_private_key(key: &str) -> Result<String, String> {
    let raw = key.trim().trim_start_matches("0x");
    let bytes = ethers::utils::hex::decode(raw)
        .map_err(|_| "The private key is not valid hex.".to_string())?;
    if bytes.len() != 32 {
        return Err("A private key must be 32 bytes.".into());
    }
    let mut secret = [0u8; 32];
    secret.copy_from_slice(&bytes);
    use ethers::signers::Signer;
    let wallet = ethers::signers::LocalWallet::from_bytes(&secret)
        .map_err(|_| "The private key is not valid.".to_string())?;
    Ok(format!("{:?}", wallet.address()))
}

// ── Debugger gateway client ─────────────────────────────────────────────────
