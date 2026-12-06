# Full CNSA 2.0 — Direct LAN/VPN Plan

Status: plan only. Branch: `cnsa2-direct` (from `lan-only-pq`).
Scope: direct peer-to-peer over LAN or a VPN. No ID server, relay, rendezvous, WebRTC, public API, or TLS-dependent path.
Goal: a fail-closed CNSA 2.0 algorithm suite for every byte on the direct session.

## 1. Decision

Build a **v3 direct protocol** and a **CNSA mode** that refuses anything older or non-compliant. Keep the current v2 hybrid code as the non-CNSA transition mode; do not mix them.

Target suite:

| Purpose | Algorithm |
|---|---|
| Key establishment | ML-KEM-1024 (FIPS 203), no X25519 |
| Peer identity | ML-DSA-87 (FIPS 204), no Ed25519 |
| Session encryption | AES-256-GCM |
| Hash / transcript / fingerprints | SHA-384 or SHA-512 |
| KDF | HKDF-SHA-384/512 |
| First-contact authentication | 32-byte pre-shared pairing key + ML-DSA-87 pin |
| Password verifier | PBKDF2-HMAC-SHA-512 (strict) or Argon2id (documented exception) |
| At-rest keys | AES-256-GCM with OS keystore wrapping |

No server-mediated path is required. The VPN only needs to provide private reachability; RustDesk’s E2E crypto is the CNSA boundary. If the VPN is inside the compliance boundary, it must be CNSA-compliant separately (WireGuard/Tailscale are not).

## 2. Current gap

| Layer | Current | Required for v3 |
|---|---|---|
| Key exchange | X25519 sealed key + ML-KEM-1024 hybrid | ML-KEM-1024 only; derive traffic keys from KEM secret + pairing key |
| Identity | Ed25519 + ML-DSA-87 hybrid | ML-DSA-87 only |
| Stream | XSalsa20-Poly1305 (`secretbox`) | AES-256-GCM; new nonce/rekey format |
| KDF | BLAKE2b (`generichash`) | HKDF-SHA-384/512 |
| Hashes | SHA-256/BLAKE2b in places | SHA-384/512 |
| Password | secretbox storage; SHA-256-family login paths | Slow verifier; password sent only inside AES-GCM |
| 2FA | TOTP SHA-1 | SHA-512 or disabled in CNSA mode |
| Trusted devices | SHA-256 + Ed25519 | SHA-384/512 + ML-DSA, or disabled |
| Updates | Ed25519; disabled in this fork | Offline ML-DSA-87 signatures if re-enabled |
| At-rest | Identity keys in config | AES-256-GCM + DPAPI/Keychain |
| Transports | TCP/UDP/WebRTC; optional TLS | Direct TCP/UDP only; WebRTC/TLS disabled |

## 3. v3 direct protocol

### 3.1 Handshake

1. Client opens the direct TCP port (default `21118`) over LAN/VPN.
2. Server sends `SignedIdV3`:
   - protocol version `3`;
   - ephemeral ML-KEM-1024 public key;
   - long-term ML-DSA-87 public key;
   - transcript fields (role, pairing-key fingerprint, nonce/salt);
   - ML-DSA-87 signature over the canonical transcript.
3. Client:
   - verifies the ML-DSA-87 signature using the pinned/known key;
   - checks the pairing-key fingerprint;
   - encapsulates to the server’s ML-KEM-1024 key;
   - sends the ML-KEM ciphertext and a client ML-DSA-87 signature over the transcript.
4. Both derive:
   - `prk = HKDF-Extract(salt = pairing_key, ikm = kem_shared, info = SHA-384(transcript))`;
   - `client_key = HKDF-Expand(prk, "client")`, `server_key = HKDF-Expand(prk, "server")`.
5. Client sends the login request inside the AES-256-GCM session; server verifies the password and approves.

Rules:
- No v0/v1/v2 fallback in CNSA mode. Wrong version, missing KEM, missing ML-DSA signature, or missing pairing key fails closed.
- No X25519 or Ed25519 in the v3 path.
- Pairing key is required for direct CNSA mode (32 bytes, base64 in the UI). The ML-DSA key pin detects identity changes.
- The pairing key authenticates first contact; the ML-DSA identity proves possession and supports pinning.

### 3.2 Stream

- AES-256-GCM, separate send/receive keys.
- Nonce: 96 bits = 32-bit direction/epoch + 64-bit counter. Explicit counter or deterministic derivation; never reuse.
- Frame: length, AEAD ciphertext, 16-byte tag; AAD binds version, direction, epoch, and frame type.
- Rekey after `2^32` frames or `2^40` bytes, whichever first: derive the next epoch from the current traffic secret + rekey transcript via HKDF-SHA-384/512; accept old epoch only for already in-flight frames.
- Zeroize keys and plaintext buffers after use.
- Replace `secretbox` only in the v3 path; keep v2 for the transition build.

### 3.3 Password authentication

- The password is sent **inside** the AES-256-GCM session, never as a fast hash and never in clear.
- The server verifies against a slow verifier; rate-limit and require approval on repeated failures.
- The password is not used as a key-encryption key.
- The client authenticates the server with ML-DSA-87 + pairing key before sending the password.

## 4. Password hashing research

The user’s instinct is right: **Argon2id is the better modern password hash than bcrypt**, and it avoids bcrypt’s 72-byte limit and GPU-friendly design. OWASP ranks Argon2id first, then scrypt, then bcrypt for legacy systems, then PBKDF2 for FIPS-required environments.

Recommended Argon2id parameters (OWASP minimums, choose one and benchmark on target hardware):
- `m=47104` KiB (46 MiB), `t=1`, `p=1`
- `m=19456` KiB (19 MiB), `t=2`, `p=1`
- `m=12288` KiB (12 MiB), `t=3`, `p=1`
- target verification under ~0.5–1 s; 16-byte random salt; PHC string (`$argon2id$v=19$m=...`).

CNSA/FIPS caveat:
- Argon2id is not a CNSA 2.0-listed algorithm; its internal hash is BLAKE2b.
- It is not FIPS 140-3 approved.
- NIST SP 800-63B-4 no longer lists specific password-hashing algorithms and encourages NIST-approved algorithms.
- For a **strict/certified** build, use **PBKDF2-HMAC-SHA-512** (OWASP: 220,000 iterations) or PBKDF2-HMAC-SHA-256 (600,000) in a FIPS-validated module.
- For a direct LAN build where password storage is local and outside the CNSA network suite, Argon2id is the stronger practical choice; document the deviation. Support both verifier formats so the deployment can switch without a data migration.

Do not use bcrypt for new storage. Legacy verifiers are allowed only long enough to rehash on successful login.

## 5. Key and secret storage

- Generate a long-term ML-DSA-87 identity keypair per device.
- Store the ML-DSA-87 secret and the 32-byte pairing key encrypted with AES-256-GCM.
- On Windows, wrap the data key with DPAPI (`CryptProtectData`) scoped to the user/machine.
- On macOS, store the data key in Keychain with `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`.
- AAD binds purpose (`rustdesk-cnsa-identity-v1`, `rustdesk-cnsa-pairing-v1`).
- Zeroize secrets; do not log them; migrate legacy plaintext secrets once.
- If the OS keystore is unavailable, fail closed in CNSA mode (no plaintext fallback).

## 6. CNSA mode enforcement

Add a build/runtime mode (`--features cnsa` and/or `cnsa-mode=Y`):

- Direct listener only; no ID/relay/rendezvous/STUN/WebRTC/TLS/API/update sync.
- Only v3; reject v0/v1/v2.
- Require ML-KEM-1024, ML-DSA-87, AES-256-GCM, SHA-384/512, HKDF-SHA-384/512.
- Require a valid pairing key for direct connections.
- Disable 2FA (or move it to SHA-512) and trusted-device Ed25519/SHA-256 paths.
- Hide the ID/relay/API settings in the UI; show "CNSA 2.0 direct", pairing fingerprint, and the direct IP/port.
- Fail closed if any non-compliant transport or option is requested.

### 6.1 Biometric trusted devices and 2FA

The strict build disables trusted devices and 2FA and falls back to the password. The current trusted-device feature is a 32-byte SHA-256 token ("remember this device"), not a WebAuthn/passkey credential; the "Fingerprint" in the UI is the peer public-key fingerprint, not Touch ID. There is no passkey/biometric login in the current app.

The planned native credential is an ML-DSA-87 device key with a SHA-384 challenge:

- macOS 26+: CryptoKit `SecureEnclave.MLDSA87.PrivateKey` with Touch ID access control; hardware-backed ML-DSA-87.
- Older macOS: Keychain-stored ML-DSA-87 key gated by Touch ID.
- Windows: ML-DSA-87 key wrapped by DPAPI/CNG and gated by Windows Hello; hardware-backed ML-DSA via TPM/Windows Hello is not generally available yet.
- 2FA: TOTP-HMAC-SHA-512 (re-enrollment) or the same ML-DSA device approval; TOTP-SHA-1 stays disabled.
- A standard passkey is not CNSA (normally P-256/Ed25519). ML-DSA passkeys exist but native macOS/Windows passkey creation support is not mainstream yet.

Blockers: trusted-device protocol redesign, macOS 26+/CryptoKit interop, Windows hardware ML-DSA availability, FIPS 140-3 validation, and enrollment/revocation UI. See `NATIVE_UI_PLAN.md` §8.1 on the `native-shell` branch. Keep the password fallback until this lands.

## 7. Work breakdown

| ID | Task | Owner | Acceptance |
|---|---|---|---|
| C1 | Crypto provider abstraction: ML-KEM-1024, ML-DSA-87, AES-256-GCM, HKDF-SHA-384/512, SHA-384/512, zeroize | reviewer | KAT tests; no secretbox/Ed25519/X25519 in the v3 module |
| C2 | v3 transcript and negotiation types; SignedIdV3; no fallback | reviewer | unit tests for version/signature/KEM failures |
| C3 | v3 stream framing: nonces, AAD, rekey, large-frame tests | local model + reviewer | fuzz/property tests; nonce-reuse guard |
| C4 | Direct server/client handshake integration; pairing-key requirement | reviewer | loopback handshake test; mismatched pairing fails |
| C5 | Password verifier: Argon2id + PBKDF2-SHA-512, PHC strings, migration, rate limits | local model + reviewer | vectors; legacy rehash-on-login; no fast hash on the wire |
| C6 | At-rest key wrapping with DPAPI/Keychain; migration | reviewer | secret round-trip; no plaintext fallback; zeroize |
| C7 | CNSA mode: disable ID/relay/WebRTC/TLS/updates/2FA; UI flags | local model + reviewer | negative tests for each disabled path |
| C8 | End-to-end Windows↔macOS over VPN; docs/runbook | reviewer | tested handshake/session/file transfer; no legacy fallback |

Local-model rules:
- Local models may implement tests, framing helpers, password migration, and UI flags.
- The reviewer owns the protocol, crypto choices, key storage, and security review.
- One task, one file set, one acceptance command. No dependency additions without approval. No changes outside the declared files.

## 8. Tests and verification

- Known-answer tests for ML-KEM-1024, ML-DSA-87, AES-256-GCM, HKDF-SHA-384/512.
- v3 handshake: wrong version, missing KEM, missing ML-DSA, wrong pairing key, tampered transcript, wrong pin.
- Stream: nonce reuse rejection, rekey boundary, large frames, truncated frames, replay/out-of-order behavior.
- Password: Argon2id/PBKDF2 vectors, PHC parsing, legacy migration, rate limiting.
- At-rest: DPAPI/Keychain round trip, wrong key failure, missing keystore failure.
- Positive: Windows↔macOS direct over WireGuard/Tailscale private IP; session, clipboard, file transfer, audio.
- Negative: v2 peer rejected; WebRTC/ID/relay request rejected; missing pairing key rejected.
- Audit: `rg` for `secretbox`, `xsalsa20`, `ed25519`, `x25519`, `blake2b` in the CNSA path; only the v2 transition code may contain them.
- Performance: handshake under 1 s on target hardware; AES-GCM throughput measured; memory within the app budget.

## 9. FIPS 140-3 track

The algorithms above are FIPS 203/204/197/180-4 algorithms, but the current Rust crates (`ml-kem`, `fips204`, `aes-gcm`, `sha2`, `argon2`) are not FIPS 140-3 validated modules.

- If the requirement is “CNSA 2.0-aligned algorithms,” this plan is sufficient.
- If the requirement is a validated/certified deployment, use a FIPS 140-3 validated crypto provider that covers ML-KEM, ML-DSA, AES-256-GCM, SHA-384/512, and PBKDF2; verify the certificate scope. This is a separate procurement/validation track and may change the implementation to a C library or HSM.
- Argon2id would not be available in a FIPS-validated build; use PBKDF2-HMAC-SHA-512 there.

## 10. Migration and compatibility

- v3 is a closed ecosystem: both peers must run the CNSA build; no fallback to v2.
- Keep the current v2 hybrid mode in a separate non-CNSA build for migration/debugging.
- Existing installs generate a new ML-DSA-87 identity and a new 32-byte pairing key; old Ed25519 keys are not trusted in CNSA mode.
- Pairing keys are distributed out-of-band; fingerprints are compared on first setup.
- The VPN must route directly; a mesh VPN that relays through DERP still protects the payload with the app E2E but does not meet “always peer-to-peer” if that is a hard requirement.

## 11. Risks

- **FIPS validation** is the largest non-code blocker.
- **Crypto library maturity/side channels**: RustCrypto/third-party PQ implementations are not validated; review and constant-time testing needed.
- **AES-GCM nonce/rekey complexity**: a bug is catastrophic; keep the design simple and test boundaries.
- **Protocol break**: no interoperability with current RustDesk; document clearly.
- **Password hash compliance**: Argon2id is stronger but not CNSA/FIPS; strict builds must use PBKDF2-SHA-512.
- **At-rest key recovery**: losing the OS keystore means losing the identity; no plaintext fallback.
- **VPN crypto**: WireGuard/Tailscale are not CNSA; treat them as untrusted transport or replace them for a full-system claim.

## 12. Definition of done

- Direct LAN/VPN path uses ML-KEM-1024 only, ML-DSA-87 only, AES-256-GCM, HKDF-SHA-384/512, SHA-384/512.
- v3 only in CNSA mode; no fallback; missing pairing key or non-compliant transport fails closed.
- Passwords are sent only inside AES-GCM and stored with PBKDF2-SHA-512 (strict) or Argon2id (documented exception).
- Identity and pairing secrets are wrapped with AES-256-GCM + DPAPI/Keychain.
- Windows↔macOS end-to-end test passes over a VPN; negative tests reject v2/WebRTC/ID/relay.
- FIPS status is documented: aligned vs validated.

## References

- OWASP Password Storage Cheat Sheet: https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html
- NIST SP 800-63B-4, password verifiers: https://pages.nist.gov/800-63-4/sp800-63b.html#passwordver
- NIST SP 800-63B FAQ (no fixed password-hash list): https://pages.nist.gov/800-63-4-Implementation-Resources/faqs/
- RFC 9106, Argon2: https://www.rfc-editor.org/rfc/rfc9106.html
- NIST SP 800-132, PBKDF2: https://csrc.nist.gov/pubs/sp/800/132/final
- NSA CNSA 2.0 suite: https://www.nsa.gov/Resources/CNSA-Suite/
- FIPS 203 (ML-KEM), FIPS 204 (ML-DSA), FIPS 197 (AES), FIPS 180-4 (SHA-2)
- FIPS 140-3: https://csrc.nist.gov/projects/cryptographic-module-validation-program
