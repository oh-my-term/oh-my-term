    // --- Crypto primitives (SubtleCrypto) ---

    // Base64 encoding/decoding helpers
    _toBase64(buf) {
        const bytes = buf instanceof Uint8Array ? buf : new Uint8Array(buf);
        if (bytes.toBase64) return bytes.toBase64();
        const CHUNK = 0x8000;
        let out = '';
        for (let i = 0; i < bytes.length; i += CHUNK) {
            out += String.fromCharCode.apply(null, bytes.subarray(i, i + CHUNK));
        }
        return btoa(out);
    }

    _fromBase64(b64) {
        if (Uint8Array.fromBase64) return Uint8Array.fromBase64(b64);
        const bin = atob(b64);
        const bytes = new Uint8Array(bin.length);
        for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
        return bytes;
    }

    // Argon2id profile for the identity vault (OWASP minimum: m=19 MiB, t=2,
    // p=1, 32-byte output). Registered in docs/kdf-domains.md (#189).
    _argon2idDefaults() {
        return { m: 19456, t: 2, p: 1 };
    }

    // Password → master bits → HKDF CryptoKey. `kdf` selects the KDF:
    // { kdf: 'argon2id', m, t, p } for new records, { iterations } (or null)
    // for legacy PBKDF2 records. Argon2id comes from the vendored hash-wasm
    // bundle (window.__omtArgon2id); if it is missing we fail loud — never
    // silently downgrade to PBKDF2.
    async _deriveMasterKey(password, salt, kdf) {
        const bits = (kdf && kdf.kdf === 'argon2id')
            ? await this._argon2idBits(password, salt, kdf)
            : await this._pbkdf2Bits(password, salt, kdf ? kdf.iterations : 210000);
        return crypto.subtle.importKey(
            'raw',
            bits,
            { name: 'HKDF' },
            false,
            ['deriveKey']
        );
    }

    // PBKDF2-SHA256 → 256 raw bits (legacy path, kept for existing records)
    async _pbkdf2Bits(password, salt, iterations) {
        const enc = new TextEncoder();
        const keyMaterial = await crypto.subtle.importKey(
            'raw',
            enc.encode(password),
            { name: 'PBKDF2' },
            false,
            ['deriveBits']
        );
        return crypto.subtle.deriveBits(
            {
                name: 'PBKDF2',
                salt: salt,
                iterations: iterations,
                hash: 'SHA-256'
            },
            keyMaterial,
            256
        );
    }

    // Argon2id (hash-wasm vendored wasm) → 32 raw bytes
    async _argon2idBits(password, salt, params) {
        const api = (typeof window !== 'undefined' && window.__omtArgon2id)
            || (typeof globalThis !== 'undefined' && globalThis.__omtArgon2id);
        if (!api || typeof api.argon2id !== 'function') {
            throw new Error('omt:kdf-unavailable');
        }
        const enc = new TextEncoder();
        return api.argon2id({
            password: enc.encode(password),
            salt: salt,
            parallelism: params.p,
            iterations: params.t,
            memorySize: params.m,
            hashLength: 32,
            outputType: 'binary'
        });
    }

    // KDF parameters carried by a stored/imported record. Argon2id records
    // carry { kdf: 'argon2id', argon2: { m, t, p } }; records without a `kdf`
    // field are legacy PBKDF2 (iterations). Returns null on out-of-range
    // parameters so a tampered record cannot demand absurd wasm memory or
    // CPU (bounds registered in docs/kdf-domains.md; the working profile is
    // m=19456/t=2/p=1, the caps leave headroom for future tightening).
    _recordKdfParams(data) {
        if (data && data.kdf === 'argon2id') {
            const a = (data.argon2 && typeof data.argon2 === 'object') ? data.argon2 : {};
            const m = Number(a.m), t = Number(a.t), p = Number(a.p);
            if (!Number.isInteger(m) || m < 8 || m > 65536
                || !Number.isInteger(t) || t < 1 || t > 16
                || !Number.isInteger(p) || p < 1 || p > 8) return null;
            return { kdf: 'argon2id', m, t, p };
        }
        const iterations = (data && data.iterations) || 210000;
        if (!Number.isInteger(iterations) || iterations < 1000 || iterations > 10000000) return null;
        return { iterations };
    }

    // HKDF-SHA256 → AES-GCM key. info is "omt-identity" or "omt-credentials"
    async _deriveSubKey(masterKey, info) {
        const enc = new TextEncoder();
        return crypto.subtle.deriveKey(
            {
                name: 'HKDF',
                hash: 'SHA-256',
                salt: new Uint8Array(0),
                info: enc.encode(info)
            },
            masterKey,
            { name: 'AES-GCM', length: 256 },
            false,
            ['encrypt', 'decrypt']
        );
    }

    // AES-256-GCM encrypt. Returns { iv, ciphertext } as base64 strings.
    async _aesEncrypt(key, plaintext) {
        const enc = new TextEncoder();
        const iv = crypto.getRandomValues(new Uint8Array(12));
        const ciphertextBuf = await crypto.subtle.encrypt(
            { name: 'AES-GCM', iv: iv },
            key,
            enc.encode(plaintext)
        );
        return {
            iv: this._toBase64(iv),
            ciphertext: this._toBase64(ciphertextBuf)
        };
    }

    // AES-256-GCM decrypt. Returns plaintext string.
    async _aesDecrypt(key, ivB64, ciphertextB64) {
        const iv = this._fromBase64(ivB64);
        const ciphertext = this._fromBase64(ciphertextB64);
        const plaintextBuf = await crypto.subtle.decrypt(
            { name: 'AES-GCM', iv: iv },
            key,
            ciphertext
        );
        const dec = new TextDecoder();
        return dec.decode(plaintextBuf);
    }

    // Generate Ed25519 keypair. Returns canonical public key "ssh-ed25519 AAAA..." (no comment —
    // the human-readable label lives in the standalone client name, see _getClientName).
    async _generateIdentityKey(algorithm = 'p384') {
        if (algorithm === 'p384') {
            const keypair = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-384' }, true, ['sign', 'verify']);
            const point = new Uint8Array(await crypto.subtle.exportKey('raw', keypair.publicKey));
            const publicKey = 'ecdsa-sha2-nistp384 ' + this._toBase64(this._p384OpenSshWire(point));
            const privateKeyJwk = await crypto.subtle.exportKey('jwk', keypair.privateKey);
            return { publicKey, privateKeyJwk };
        }
        if (algorithm !== 'ed25519') throw new Error('Unsupported terminal identity algorithm');
        const keypair = await crypto.subtle.generateKey(
            'Ed25519',
            true,
            ['sign', 'verify']
        );

        // Export raw 32-byte public key
        const rawPub = new Uint8Array(await crypto.subtle.exportKey('raw', keypair.publicKey));

        // Build OpenSSH wire format: [4-byte-BE-len]["ssh-ed25519"][4-byte-BE-len][32-byte-pubkey]
        const algName = new TextEncoder().encode('ssh-ed25519');
        const totalLen = 4 + algName.length + 4 + rawPub.length;
        const wire = new Uint8Array(totalLen);
        let offset = 0;

        // 4-byte big-endian length of "ssh-ed25519"
        const view = new DataView(wire.buffer);
        view.setUint32(offset, algName.length, false);
        offset += 4;
        wire.set(algName, offset);
        offset += algName.length;

        // 4-byte big-endian length of public key bytes
        view.setUint32(offset, rawPub.length, false);
        offset += 4;
        wire.set(rawPub, offset);

        const publicKey = 'ssh-ed25519 ' + this._toBase64(wire);

        // Export private key as JWK
        const privateKeyJwk = await crypto.subtle.exportKey('jwk', keypair.privateKey);

        return { publicKey, privateKeyJwk };
    }

    // Check if stored identity requires a password to unlock
    _isIdentityEncrypted() {
        const stored = localStorage.getItem('omt_identity');
        if (!stored) return false;
        const data = JSON.parse(stored);
        if (data._pending) return false;
        return data.encrypted !== false; // old format (no flag) = encrypted
    }

    // Human-readable label appended to the public key as its SSH comment. Stored independently of
    // the keypair so renaming does not require regenerating the key (which would drop existing
    // authorizations). Only used for browser-generated identities; native (omtn) identities carry
    // their own comment from the host.
    _getClientName() {
        return localStorage.getItem('omt_client_name') || '';
    }

    _setClientName(name) {
        const cleaned = (name || '').replace(/[\r\n]+/g, ' ').trim();
        if (cleaned) {
            localStorage.setItem('omt_client_name', cleaned);
        } else {
            localStorage.removeItem('omt_client_name');
        }
    }

    // Browser identity public key (canonical) with the current client name appended as the SSH
    // comment. Synchronous — use when not on the native bridge (which carries its own comment).
    _identityPublicKeyWithClientName() {
        if (!this._identity) return '';
        const canon = this._identity.publicKey;
        const name = this._getClientName();
        return name ? `${canon} ${name}` : canon;
    }

    // One-time upgrade: older identities baked the comment into the stored public_key. Split it
    // into the standalone client name and persist a canonical public_key so the comment can be
    // edited later without touching the key.
    _migrateIdentityComment() {
        if (!this._identity || !this._identity.publicKey) return;
        const parts = this._identity.publicKey.split(/\s+/).filter(Boolean);
        if (parts.length <= 2) return; // already canonical
        const comment = parts.slice(2).join(' ');
        const canonical = parts.slice(0, 2).join(' ');
        this._identity.publicKey = canonical;
        if (localStorage.getItem('omt_client_name') === null) {
            localStorage.setItem('omt_client_name', comment);
        }
        const stored = localStorage.getItem('omt_identity');
        if (!stored) return;
        const revision = this._browserIdentityVersion();
        void this._withBrowserIdentityLock(() => {
            if (this._browserIdentityVersion() !== revision || localStorage.getItem('omt_identity') !== stored) return;
            const data = JSON.parse(stored);
            if (data.public_key === canonical) return;
            data.public_key = canonical;
            localStorage.setItem('omt_identity', JSON.stringify(data));
        }).catch(() => { /* leave storage untouched on failure */ });
    }

    _browserIdentityVersion() {
        return JSON.stringify([this._browserIdentityRevision || 0, localStorage.getItem('omt_browser_identity_reset')]);
    }

    async _withBrowserIdentityLock(fn) {
        // Pair the version check and write with the cross-tab reset on
        // engines that provide Web Locks. The shared version also rejects
        // operations that finish before a queued storage event arrives.
        const locks = globalThis.navigator?.locks;
        return locks ? locks.request('omt-browser-identity', fn) : fn();
    }

    _publishBrowserIdentityReset() {
        try {
            localStorage.setItem('omt_browser_identity_reset', crypto.getRandomValues(new Uint32Array(4)).join('-'));
            return true;
        } catch (_) {
            return false;
        }
    }

    _resetBrowserIdentity() {
        this._browserIdentityRevision = (this._browserIdentityRevision || 0) + 1;
        this._identity = null;
        this._identityKey = null;
        this._credentialKey = null;
        this._userKeyPub = null;
        this._cryptoReady = false;
        try {
            sessionStorage.removeItem('omt_crypto_ready');
            return true;
        } catch (_) {
            return false;
        }
    }

    // Create unprotected identity (no password, private key stored as plaintext JWK)
    async _createIdentity(keyName, isStale, algorithm) {
        const revision = this._browserIdentityVersion();
        const { publicKey, privateKeyJwk } = await this._generateIdentityKey(algorithm);
        await this._withBrowserIdentityLock(() => {
            if (this._browserIdentityVersion() !== revision || isStale?.()) {
                // Superseded flow: the key exists only in this frame — drop it
                // instead of committing over the newer flow's identity.
                throw new Error('login flow superseded');
            }
            const record = {
                public_key: publicKey,
                private_key_jwk: privateKeyJwk,
                encrypted: false,
                created_at: new Date().toISOString()
            };
            localStorage.setItem('omt_identity', JSON.stringify(record));
            this._identity = { publicKey, privateKeyJwk };
            this._cryptoReady = true;
            sessionStorage.setItem('omt_crypto_ready', '1');
            if (keyName) this._setClientName(keyName);
        });
    }

    // Create password-protected identity (Argon2id — #189; legacy records use
    // PBKDF2 and are migrated on unlock)
    async _createProtectedIdentity(password, keyName, isStale, algorithm) {
        const revision = this._browserIdentityVersion();
        const salt = crypto.getRandomValues(new Uint8Array(16));
        const argon2 = this._argon2idDefaults();
        // Everything computes into LOCALS first (codex r4: the shared
        // _identityKey/_credentialKey must not be written until the flow is
        // known current — a stale KDF wait used to leave the OLD flow's
        // keys in memory on top of the new flow's disk identity).
        const masterKey = await this._deriveMasterKey(password, salt, { kdf: 'argon2id', ...argon2 });
        const identityKey = await this._deriveSubKey(masterKey, 'omt-identity');
        const credentialKey = await this._deriveSubKey(masterKey, 'omt-credentials');

        const { publicKey, privateKeyJwk } = await this._generateIdentityKey(algorithm);
        const privKeyStr = JSON.stringify(privateKeyJwk);
        const { iv, ciphertext } = await this._aesEncrypt(identityKey, privKeyStr);
        await this._withBrowserIdentityLock(() => {
            if (this._browserIdentityVersion() !== revision || isStale?.()) {
                throw new Error('login flow superseded');
            }
            this._identityKey = identityKey;
            this._credentialKey = credentialKey;

            const record = {
                public_key: publicKey,
                private_key_enc: ciphertext,
                private_key_iv: iv,
                salt: this._toBase64(salt),
                kdf: 'argon2id',
                argon2: argon2,
                encrypted: true,
                created_at: new Date().toISOString()
            };
            localStorage.setItem('omt_identity', JSON.stringify(record));
            this._identity = { publicKey, privateKeyJwk };
            this._cryptoReady = true;
            sessionStorage.setItem('omt_crypto_ready', '1');
            if (keyName) this._setClientName(keyName);
        });
    }

    // Load an unprotected identity from localStorage
    _loadIdentity() {
        const stored = localStorage.getItem('omt_identity');
        if (!stored) return false;
        const data = JSON.parse(stored);
        if (!data.public_key || data.encrypted !== false || !data.private_key_jwk) return false;
        this._identity = { publicKey: data.public_key, privateKeyJwk: data.private_key_jwk };
        this._migrateIdentityComment();
        this._cryptoReady = true;
        sessionStorage.setItem('omt_crypto_ready', '1');
        return true;
    }

    // Unlock a password-protected identity. Records store their KDF
    // (Argon2id for new ones, PBKDF2 for legacy); a successful legacy unlock
    // re-encrypts the record with Argon2id in place (#189, one-time
    // migration — no flag day).
    async _unlockIdentity(password, isStale) {
        const revision = this._browserIdentityVersion();
        const stale = () => this._browserIdentityVersion() !== revision || isStale?.();
        const stored = localStorage.getItem('omt_identity');
        if (!stored) throw new Error('No identity stored');
        const data = JSON.parse(stored);

        const kdf = this._recordKdfParams(data);
        if (!kdf) throw new Error('omt:bad-kdf-params');
        const salt = this._fromBase64(data.salt);
        // Same locals-then-commit discipline as _createProtectedIdentity:
        // a stale unlock arriving after a newer flow created its identity
        // must not overwrite memory or trigger the disk migration
        // (codex r4).
        const masterKey = await this._deriveMasterKey(password, salt, kdf);
        if (stale()) {
            throw new Error('login flow superseded');
        }
        const identityKey = await this._deriveSubKey(masterKey, 'omt-identity');
        const credentialKey = await this._deriveSubKey(masterKey, 'omt-credentials');
        const privKeyStr = await this._aesDecrypt(
            identityKey,
            data.private_key_iv,
            data.private_key_enc
        );
        const privateKeyJwk = JSON.parse(privKeyStr);
        await this._verifyP384IdentityPair(data.public_key, privateKeyJwk);
        await this._withBrowserIdentityLock(() => {
            if (stale() || localStorage.getItem('omt_identity') !== stored) {
                throw new Error('login flow superseded');
            }
            this._identityKey = identityKey;
            this._credentialKey = credentialKey;
            this._identity = { publicKey: data.public_key, privateKeyJwk };
            this._migrateIdentityComment();
            this._cryptoReady = true;
            sessionStorage.setItem('omt_crypto_ready', '1');
        });

        if (data.kdf !== 'argon2id' && !stale()) {
            await this._reencryptIdentityArgon2id(password, data, stale);
        }
    }

    // Re-encrypt a just-unlocked legacy (PBKDF2) record with Argon2id: fresh
    // salt, fresh derived keys, same JWK. The identity is already unlocked in
    // memory, so a failure here keeps the PBKDF2 record on disk and retries
    // on the next unlock — not a security downgrade, just a deferred
    // migration.
    async _reencryptIdentityArgon2id(password, data, isStale) {
        const revision = this._browserIdentityVersion();
        try {
            const argon2 = this._argon2idDefaults();
            const salt = crypto.getRandomValues(new Uint8Array(16));
            const masterKey = await this._deriveMasterKey(password, salt, { kdf: 'argon2id', ...argon2 });
            const identityKey = await this._deriveSubKey(masterKey, 'omt-identity');
            const credentialKey = await this._deriveSubKey(masterKey, 'omt-credentials');
            if (this._browserIdentityVersion() !== revision || isStale?.()) return;
            const { iv, ciphertext } = await this._aesEncrypt(identityKey, JSON.stringify(this._identity.privateKeyJwk));
            await this._withBrowserIdentityLock(() => {
                if (this._browserIdentityVersion() !== revision || isStale?.()) return;
                const next = {
                    // this._identity.publicKey, not data.public_key — comment
                    // migration above may have canonicalized it in memory.
                    public_key: this._identity.publicKey,
                    private_key_enc: ciphertext,
                    private_key_iv: iv,
                    salt: this._toBase64(salt),
                    kdf: 'argon2id',
                    argon2: argon2,
                    encrypted: true,
                    created_at: data.created_at
                };
                localStorage.setItem('omt_identity', JSON.stringify(next));
                // Only after the record is durably on disk: swap the running
                // session's keys in, both at once, so they always match the
                // stored KDF (anything failing above keeps the PBKDF2 record
                // AND the PBKDF2-derived keys — no mixed state).
                this._identityKey = identityKey;
                this._credentialKey = credentialKey;
            });
        } catch (e) {
            console.warn('Argon2id re-encryption failed; keeping PBKDF2 record', e);
        }
    }

    // Map an unlock/decrypt failure to a specific i18n key when retrying the
    // password cannot possibly help (tampered KDF parameters, missing
    // Argon2id wasm) — otherwise null and callers show the wrong-password
    // copy. Keeps users from pointlessly re-typing passwords at a broken
    // record.
    _unlockFailureKey(e) {
        const msg = String((e && e.message) || '');
        if (msg === 'omt:bad-kdf-params' || msg === 'omt:kdf-unavailable') {
            return 'settings_identity_kdf_unavailable';
        }
        return null;
    }

    // --- Identity backup (export / import) ---
    // Envelope format shared by the browser export and the omtn-android native
    // export so a backup made on either side imports on the browser side.

    // Build the backup envelope. `record` is an omt_identity localStorage record
    // (or the equivalent built from the native bridge); it is deep-copied as-is.
    _identityBackupEnvelope(record, clientName) {
        return {
            type: 'omt-identity-backup',
            version: 1,
            exported_at: new Date().toISOString(),
            client_name: String(clientName || '').trim(),
            identity: JSON.parse(JSON.stringify(record)),
        };
    }

    // Re-encrypt an unprotected record with a password chosen at export time.
    // Uses the same Argon2id+HKDF+AES-GCM scheme as _createProtectedIdentity,
    // but derives into LOCAL keys only — an export must not disturb the in-memory
    // unlock state (_identityKey/_credentialKey) of the running session.
    async _protectIdentityRecordForExport(record, password) {
        const salt = crypto.getRandomValues(new Uint8Array(16));
        const argon2 = this._argon2idDefaults();
        const masterKey = await this._deriveMasterKey(password, salt, { kdf: 'argon2id', ...argon2 });
        const identityKey = await this._deriveSubKey(masterKey, 'omt-identity');
        const { iv, ciphertext } = await this._aesEncrypt(identityKey, JSON.stringify(record.private_key_jwk));
        return {
            public_key: record.public_key,
            private_key_enc: ciphertext,
            private_key_iv: iv,
            salt: this._toBase64(salt),
            kdf: 'argon2id',
            argon2: argon2,
            encrypted: true,
            created_at: record.created_at,
        };
    }

    // Backup file name: omt-identity-<fingerprint16>-<YYYYMMDD>.json, falling
    // back to the sanitized client name (then "key") when the fingerprint is
    // unavailable.
    async _identityBackupFileName(record, clientName) {
        let stem = '';
        try {
            if (typeof this._ed25519RawFromOpenSshPublicKey === 'function'
                && typeof this._ed25519SshFingerprint === 'function') {
                const raw = this._ed25519RawFromOpenSshPublicKey(record.public_key);
                const fp = await this._ed25519SshFingerprint(raw);
                stem = String(fp || '').replace(/^SHA256:/, '').replace(/[^A-Za-z0-9]/g, '').slice(0, 16);
            }
        } catch (_) { /* fingerprint is cosmetic — fall back to client name */ }
        if (!stem) {
            stem = String(clientName || '').replace(/[^A-Za-z0-9@._-]/g, '').slice(0, 24);
        }
        const date = new Date().toISOString().slice(0, 10).replace(/-/g, '');
        return `omt-identity-${stem || 'key'}-${date}.json`;
    }

    // Constant-time-ish check that an Ed25519 JWK's public half (x) matches the
    // OpenSSH-format public key. Pure base64 comparison — no WebCrypto import, so
    // it works in JSDOM tests and old WebViews where exportKey('raw') is shaky.
    _identityJwkXMatchesPublicKey(publicKey, jwk) {
        if (jwk?.kty === 'EC' && jwk.crv === 'P-384') {
            try {
                const { algorithm, raw } = this._connectionPublicKey(publicKey);
                const [x, y, d] = [jwk.x, jwk.y, jwk.d].map((s) => this._b64UrlToBytes(s));
                return algorithm === 2 && [x, y, d].every((bytes) => bytes.length === 48)
                    && this._constantTimeEqual(raw, this._authBytes(Uint8Array.of(4), x, y));
            } catch (_) { return false; }
        }
        if (!jwk || typeof jwk !== 'object' || jwk.kty !== 'OKP' || jwk.crv !== 'Ed25519') return false;
        if (typeof jwk.d !== 'string' || !jwk.d || typeof jwk.x !== 'string' || !jwk.x) return false;
        if (typeof this._ed25519RawFromOpenSshPublicKey !== 'function') return false;
        let x, raw;
        try {
            // WebCrypto JWK uses unpadded base64url; _fromBase64 wants standard base64.
            let b64 = jwk.x.replace(/-/g, '+').replace(/_/g, '/');
            while (b64.length % 4) b64 += '=';
            x = this._fromBase64(b64);
            const canonical = String(publicKey || '').trim().split(/\s+/).slice(0, 2).join(' ');
            raw = this._ed25519RawFromOpenSshPublicKey(canonical);
        } catch (_) { return false; }
        if (!x || x.length !== 32 || !raw || raw.length !== 32) return false;
        let diff = 0;
        for (let i = 0; i < 32; i++) diff |= x[i] ^ raw[i];
        return diff === 0;
    }

    // Parse and structurally validate an identity key file. Accepts the
    // omt-identity-backup JSON envelope and unencrypted OpenSSH / PKCS#8 Ed25519
    // private key PEMs (ssh-keygen's native formats). Returns { record, clientName };
    // throws Error('omt-import:<reason>') with reason ∈
    // json|type|version|record|mismatch|encrypted|pem. Async because the PKCS#8
    // path derives the public half via WebCrypto.
    async _parseIdentityBackup(text) {
        const raw = String(text || '');
        const trimmed = raw.trim();
        if (trimmed.startsWith('{')) {
            const parsed = this._parseIdentityBackupEnvelope(raw);
            await this._verifyP384IdentityPair(parsed.record.public_key, parsed.record.private_key_jwk);
            return parsed;
        }
        if (/-----BEGIN OPENSSH PRIVATE KEY-----/.test(trimmed)) {
            const parsed = this._identityFromOpenSshPem(raw);
            await this._verifyP384IdentityPair(parsed.publicKey, parsed.jwk);
            return {
                record: { public_key: parsed.publicKey, private_key_jwk: parsed.jwk, encrypted: false },
                clientName: this._sanitizeBackupClientName(parsed.comment),
            };
        }
        if (/-----BEGIN PRIVATE KEY-----/.test(trimmed)) {
            const parsed = await this._identityFromPkcs8Pem(raw);
            await this._verifyP384IdentityPair(parsed.publicKey, parsed.jwk);
            return {
                record: { public_key: parsed.publicKey, private_key_jwk: parsed.jwk, encrypted: false },
                clientName: '',
            };
        }
        throw new Error('omt-import:type');
    }

    async _verifyP384IdentityPair(publicKey, jwk) {
        if (jwk?.crv !== 'P-384') return;
        if (!this._identityJwkXMatchesPublicKey(publicKey, jwk)) throw new Error('omt-import:mismatch');
        try {
            const { raw } = this._connectionPublicKey(publicKey);
            const curve = { name: 'ECDSA', namedCurve: 'P-384' };
            const algorithm = { name: 'ECDSA', hash: 'SHA-384' };
            const signingKey = await crypto.subtle.importKey('jwk', jwk, curve, false, ['sign']);
            const verifyingKey = await crypto.subtle.importKey('raw', raw, curve, false, ['verify']);
            const challenge = new TextEncoder().encode('omt-terminal-identity-import-v1');
            const signature = await crypto.subtle.sign(algorithm, signingKey, challenge);
            if (!await crypto.subtle.verify(algorithm, verifyingKey, signature, challenge)) throw new Error();
        } catch (_) { throw new Error('omt-import:mismatch'); }
    }

    _sanitizeBackupClientName(name) {
        const s = String(name || '');
        if (s.length <= 128 && !/[\r\n]/.test(s)) return s.trim();
        return '';
    }

    // JSON envelope branch of _parseIdentityBackup. `created_at` is optional
    // (native exports have no such metadata).
    _parseIdentityBackupEnvelope(text) {
        let data;
        try {
            data = JSON.parse(text);
        } catch (_) { throw new Error('omt-import:json'); }
        if (!data || typeof data !== 'object' || Array.isArray(data)
            || data.type !== 'omt-identity-backup') throw new Error('omt-import:type');
        if (data.version !== 1) throw new Error('omt-import:version');
        const rec = data.identity;
        if (!rec || typeof rec !== 'object' || Array.isArray(rec)) throw new Error('omt-import:record');
        const publicKey = typeof rec.public_key === 'string' ? rec.public_key.trim() : '';
        if (!/^(ssh-ed25519|ecdsa-sha2-nistp384)\s+[A-Za-z0-9+/=]+$/.test(publicKey)) throw new Error('omt-import:record');
        if (rec.encrypted === false) {
            const jwk = rec.private_key_jwk;
            if (!this._identityJwkShapeOk(jwk)) throw new Error('omt-import:record');
            if (!this._identityJwkXMatchesPublicKey(publicKey, jwk)) throw new Error('omt-import:mismatch');
        } else {
            // encrypted: true — or legacy records without the flag, which are
            // treated as encrypted (same rule as _isIdentityEncrypted).
            if (typeof rec.private_key_enc !== 'string' || !rec.private_key_enc
                || typeof rec.private_key_iv !== 'string' || !rec.private_key_iv
                || typeof rec.salt !== 'string' || !rec.salt) throw new Error('omt-import:record');
            if (rec.kdf === 'argon2id') {
                // parameter range check shared with unlock (rejects tampered
                // envelopes that request absurd wasm memory)
                if (!this._recordKdfParams(rec)) throw new Error('omt-import:record');
            } else if (!Number.isInteger(rec.iterations)
                || rec.iterations < 1000 || rec.iterations > 10000000) {
                throw new Error('omt-import:record');
            }
        }
        return {
            record: { ...rec, public_key: publicKey },
            clientName: typeof data.client_name === 'string'
                ? this._sanitizeBackupClientName(data.client_name)
                : '',
        };
    }

    // Verify a password against an encrypted backup record WITHOUT touching any
    // instance state (wrong password must leave localStorage untouched). Decrypts,
    // then re-checks the JWK↔public_key match so a tampered envelope is rejected.
    // Mirrors the decrypt half of _unlockIdentity; keep the two in sync.
    async _verifyProtectedIdentityRecord(record, password) {
        const kdf = this._recordKdfParams(record);
        if (!kdf) throw new Error('omt-import:record');
        const masterKey = await this._deriveMasterKey(
            password, this._fromBase64(record.salt), kdf);
        const identityKey = await this._deriveSubKey(masterKey, 'omt-identity');
        const privKeyStr = await this._aesDecrypt(identityKey, record.private_key_iv, record.private_key_enc);
        const jwk = JSON.parse(privKeyStr);
        if (!this._identityJwkXMatchesPublicKey(record.public_key, jwk)) throw new Error('omt-import:mismatch');
        await this._verifyP384IdentityPair(record.public_key, jwk);
        return jwk;
    }

    // --- OpenSSH private-key interop ---
    // Exports the identity as an unencrypted "openssh-key-v1" Ed25519 key
    // (ssh-keygen's native format) and imports such files back. Encrypted
    // OpenSSH keys use the bcrypt KDF; we deliberately do not implement it —
    // encrypted export goes through the omt-identity-backup envelope instead,
    // and encrypted imports ask the user to strip the passphrase first.

    _b64UrlToBytes(s) {
        let b64 = String(s || '').replace(/-/g, '+').replace(/_/g, '/');
        while (b64.length % 4) b64 += '=';
        return this._fromBase64(b64);
    }

    _b64Url(bytes) {
        return this._toBase64(bytes).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
    }

    // Encode {jwk, comment} → "-----BEGIN OPENSSH PRIVATE KEY-----" PEM.
    // Structure: magic "openssh-key-v1\0", cipher "none", kdf "none", kdfoptions "",
    // N=1, pubkey blob, private block (check ints, "ssh-ed25519", pub, seed||pub, comment, padding).
    _openSshPrivatePemFromJwk(jwk, comment) {
        if (!this._identityJwkShapeOk(jwk)) throw new Error('invalid identity JWK');
        const seed = this._b64UrlToBytes(jwk.d);
        const x = this._b64UrlToBytes(jwk.x);
        const p384 = jwk.crv === 'P-384';
        const y = p384 ? this._b64UrlToBytes(jwk.y) : null;
        const size = p384 ? 48 : 32;
        if (seed.length !== size || x.length !== size || (p384 && y.length !== size)) throw new Error('invalid identity JWK');
        const pub = p384 ? this._authBytes(Uint8Array.of(4), x, y) : x;
        const enc = new TextEncoder();
        const alg = enc.encode(p384 ? 'ecdsa-sha2-nistp384' : 'ssh-ed25519');
        const commentBytes = enc.encode(String(comment || ''));
        const u32 = (n) => { const out = new Uint8Array(4); new DataView(out.buffer).setUint32(0, n >>> 0, false); return out; };
        // flatten helper: build one buffer from mixed u32/bytes parts
        const build = (parts) => {
            const len = parts.reduce((a, p) => a + p.length, 0);
            const out = new Uint8Array(len);
            let o = 0;
            for (const p of parts) { out.set(p, o); o += p.length; }
            return out;
        };
        const strParts = (bytes) => { const b = bytes instanceof Uint8Array ? bytes : enc.encode(bytes); return [u32(b.length), b]; };
        const pubblob = build([...strParts(alg), ...(p384 ? strParts('nistp384') : []), ...strParts(pub)]);
        let scalar = seed;
        if (p384) {
            const start = seed.findIndex((byte) => byte !== 0);
            if (start < 0) throw new Error('invalid P-384 private scalar');
            scalar = seed.slice(start);
            if (scalar[0] & 0x80) scalar = build([Uint8Array.of(0), scalar]);
        }
        // private block; openssh pads it to a multiple of 8 bytes
        const checks = crypto.getRandomValues(new Uint8Array(4));
        let priv = build([
            checks, checks,                          // check1 == check2
            pubblob,
            ...strParts(p384 ? scalar : build([seed, pub])),
            ...strParts(commentBytes),
        ]);
        const padLen = (8 - (priv.length % 8)) % 8;
        if (padLen) {
            const pad = new Uint8Array(padLen);
            for (let i = 0; i < padLen; i++) pad[i] = i + 1;
            priv = build([priv, pad]);
        }
        const magic = enc.encode('openssh-key-v1\u0000');
        const body = build([
            magic, ...strParts('none'), ...strParts('none'), ...strParts(''),
            u32(1), ...strParts(pubblob), ...strParts(priv),
        ]);
        const b64 = this._toBase64(body);
        const lines = b64.match(/.{1,70}/g) || [];
        return `-----BEGIN OPENSSH PRIVATE KEY-----\n${lines.join('\n')}\n-----END OPENSSH PRIVATE KEY-----\n`;
    }

    _identityJwkShapeOk(jwk) {
        return !!(jwk && typeof jwk === 'object'
            && (jwk.kty === 'OKP' && jwk.crv === 'Ed25519'
                || jwk.kty === 'EC' && jwk.crv === 'P-384' && typeof jwk.y === 'string' && jwk.y)
            && typeof jwk.d === 'string' && jwk.d && typeof jwk.x === 'string' && jwk.x);
    }

    // Parse an unencrypted "openssh-key-v1" Ed25519 PEM → { jwk, comment, publicKey }.
    // Throws Error('omt-import:<reason>') with reason ∈ encrypted|pem.
    _identityFromOpenSshPem(text) {
        const m = String(text || '').match(/-----BEGIN OPENSSH PRIVATE KEY-----([\s\S]*?)-----END OPENSSH PRIVATE KEY-----/);
        if (!m) throw new Error('omt-import:pem');
        let bytes;
        try {
            bytes = this._fromBase64(m[1].replace(/\s+/g, ''));
        } catch (_) { throw new Error('omt-import:pem'); }
        let off = 0;
        const take = (n) => {
            if (off + n > bytes.length) throw new Error('omt-import:pem');
            const out = bytes.slice(off, off + n);
            off += n;
            return out;
        };
        const takeStr = () => {
            const lenBuf = take(4);
            const len = (lenBuf[0] << 24) | (lenBuf[1] << 16) | (lenBuf[2] << 8) | lenBuf[3];
            if (len < 0 || len > 65536) throw new Error('omt-import:pem');
            return take(len);
        };
        const dec = new TextDecoder();
        const magic = dec.decode(take(15));
        if (magic !== 'openssh-key-v1\u0000') throw new Error('omt-import:pem');
        const cipher = dec.decode(takeStr());
        const kdf = dec.decode(takeStr());
        takeStr(); // kdfoptions
        const nkeys = take(4);
        if (cipher !== 'none' || kdf !== 'none') throw new Error('omt-import:encrypted');
        if (nkeys[3] !== 1 || nkeys[0] || nkeys[1] || nkeys[2]) throw new Error('omt-import:pem');
        const pubblob = takeStr();
        const priv = takeStr();
        // public blob: string alg + string pub
        let po = 0;
        const privTake = (n) => { if (po + n > priv.length) throw new Error('omt-import:pem'); const out = priv.slice(po, po + n); po += n; return out; };
        const privStr = () => {
            const b = privTake(4);
            const len = (b[0] << 24) | (b[1] << 16) | (b[2] << 8) | b[3];
            if (len < 0 || len > 65536) throw new Error('omt-import:pem');
            return privTake(len);
        };
        const c1 = privTake(4), c2 = privTake(4);
        let diff = 0;
        for (let i = 0; i < 4; i++) diff |= c1[i] ^ c2[i];
        if (diff) throw new Error('omt-import:pem'); // check ints must match
        const privAlg = dec.decode(privStr());
        const p384 = privAlg === 'ecdsa-sha2-nistp384';
        if (p384 && dec.decode(privStr()) !== 'nistp384') throw new Error('omt-import:pem');
        const privPub = privStr();
        const key64 = privStr();
        const comment = dec.decode(privStr());
        if (!p384 && (privAlg !== 'ssh-ed25519' || key64.length !== 64)) throw new Error('omt-import:pem');
        if (p384) {
            if (!this._constantTimeEqual(this._p384OpenSshWire(privPub), pubblob)) throw new Error('omt-import:mismatch');
            const scalar = key64[0] === 0 ? key64.slice(1) : key64;
            if (key64.length === 0 || key64[0] & 0x80 || scalar.length < 1 || scalar.length > 48
                || scalar[0] === 0 || key64[0] === 0 && !(scalar[0] & 0x80)) throw new Error('omt-import:pem');
            const d = new Uint8Array(48);
            d.set(scalar, 48 - scalar.length);
            return {
                jwk: { kty: 'EC', crv: 'P-384', d: this._b64Url(d), x: this._b64Url(privPub.slice(1, 49)), y: this._b64Url(privPub.slice(49)) },
                comment,
                publicKey: 'ecdsa-sha2-nistp384 ' + this._toBase64(pubblob),
            };
        }
        // public blob parse (after priv parse to keep cursor math simple, on the original bytes)
        let qo = 0;
        const pubTake = (n) => { if (qo + n > pubblob.length) throw new Error('omt-import:pem'); const out = pubblob.slice(qo, qo + n); qo += n; return out; };
        const pubStr = () => {
            const b = pubTake(4);
            const len = (b[0] << 24) | (b[1] << 16) | (b[2] << 8) | b[3];
            if (len < 0 || len > 65536) throw new Error('omt-import:pem');
            return pubTake(len);
        };
        const pubAlg = dec.decode(pubStr());
        const pub = pubStr();
        if (pubAlg !== 'ssh-ed25519' || pub.length !== 32) throw new Error('omt-import:pem');
        // cross-check every copy of the public key
        let d1 = 0, d2 = 0;
        for (let i = 0; i < 32; i++) {
            d1 |= key64[32 + i] ^ pub[i];
            d2 |= privPub[i] ^ pub[i];
        }
        if (d1 || d2) throw new Error('omt-import:mismatch');
        const seed = key64.slice(0, 32);
        return {
            jwk: { kty: 'OKP', crv: 'Ed25519', d: this._b64Url(seed), x: this._b64Url(pub) },
            comment: comment,
            publicKey: 'ssh-ed25519 ' + this._toBase64(pubblob),
        };
    }

    // Parse an unencrypted PKCS#8 Ed25519 PEM ("BEGIN PRIVATE KEY") via WebCrypto
    // (native pkcs8 import + jwk export derives the public half). Same return shape.
    async _identityFromPkcs8Pem(text) {
        const m = String(text || '').match(/-----BEGIN PRIVATE KEY-----([\s\S]*?)-----END PRIVATE KEY-----/);
        if (!m) throw new Error('omt-import:pem');
        let der;
        try {
            der = this._fromBase64(m[1].replace(/\s+/g, ''));
        } catch (_) { throw new Error('omt-import:pem'); }
        let jwk;
        try {
            const key = await crypto.subtle.importKey('pkcs8', der, { name: 'Ed25519' }, true, ['sign']);
            jwk = await crypto.subtle.exportKey('jwk', key);
        } catch (_) {
            try {
                const key = await crypto.subtle.importKey('pkcs8', der, { name: 'ECDSA', namedCurve: 'P-384' }, true, ['sign']);
                jwk = await crypto.subtle.exportKey('jwk', key);
            } catch (_) { throw new Error('omt-import:record'); }
        }
        if (!this._identityJwkShapeOk(jwk)) throw new Error('omt-import:record');
        const pub = this._b64UrlToBytes(jwk.x);
        if (jwk.crv === 'P-384') {
            const point = this._authBytes(Uint8Array.of(4), pub, this._b64UrlToBytes(jwk.y));
            return { jwk, comment: '', publicKey: 'ecdsa-sha2-nistp384 ' + this._toBase64(this._p384OpenSshWire(point)) };
        }
        const enc = new TextEncoder();
        const alg = enc.encode('ssh-ed25519');
        const u32 = (n) => { const out = new Uint8Array(4); new DataView(out.buffer).setUint32(0, n, false); return out; };
        const wire = new Uint8Array(4 + alg.length + 4 + pub.length);
        const view = new DataView(wire.buffer);
        view.setUint32(0, alg.length, false);
        wire.set(alg, 4);
        view.setUint32(4 + alg.length, pub.length, false);
        wire.set(pub, 4 + alg.length + 4);
        return { jwk: jwk, comment: '', publicKey: 'ssh-ed25519 ' + this._toBase64(wire) };
    }

    // First-run identity protection prompt (R13e). Resolves with
    // { action: 'protect', password } or { action: 'skip' }. Both choices
    // are explicit buttons — the overlay is not clickable so the dialog
    // cannot be dismissed into a silent default.
    _promptIdentityProtection() {
        return new Promise((resolve) => {
            const modal = document.createElement('div');
            modal.className = 'modal-overlay';
            modal.style.display = 'flex';
            modal.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="modal-content identity-protect-modal" style="padding:24px;max-width:460px">
                <h3>${this.tHtml('identity_protect_title')}</h3>
                <p class="identity-protect-intro">${this.tHtml('identity_protect_intro')}</p>
                <button type="button" class="modal-btn" id="_identityCompat" aria-pressed="false">${this.tHtml('identity_use_legacy_algorithm')}</button>
                <div class="modal-field">
                    <label for="_identityProtectPw">${this.tHtml('identity_protect_password')}</label>
                    <input id="_identityProtectPw" type="password" autocomplete="new-password">
                </div>
                <div class="modal-field">
                    <label for="_identityProtectPw2">${this.tHtml('identity_protect_password_confirm')}</label>
                    <input id="_identityProtectPw2" type="password" autocomplete="new-password">
                </div>
                <div class="identity-protect-error" id="_identityProtectError" style="display:none"></div>
                <p class="identity-protect-warning" style="color: var(--omt-danger); white-space: pre-wrap;">${this.tHtml('identity_unprotected_body')}</p>
                <label style="display:flex;gap:8px;align-items:flex-start;margin:12px 0;">
                    <input type="checkbox" id="_identityProtectAck" style="margin-top:3px;">
                    <span>${this.tHtml('identity_unprotected_ack')}</span>
                </label>
                <div style="display:flex;gap:8px;justify-content:flex-end;flex-wrap:wrap">
                    <button type="button" class="modal-btn" id="_identityProtectSkip" disabled>${this.tHtml('identity_protect_skip')}</button>
                    <button type="button" class="modal-btn primary" id="_identityProtectOk">${this.tHtml('identity_protect_set')}</button>
                </div>
            </div>`);
            document.body.appendChild(modal);
            const pw = modal.querySelector('#_identityProtectPw');
            const pw2 = modal.querySelector('#_identityProtectPw2');
            const errEl = modal.querySelector('#_identityProtectError');
            const compat = modal.querySelector('#_identityCompat');
            const algorithm = () => compat?.getAttribute('aria-pressed') === 'true' ? 'ed25519' : 'p384';
            if (compat) compat.onclick = () => compat.setAttribute('aria-pressed', String(algorithm() !== 'ed25519'));

            const fail = (key) => {
                errEl.textContent = this.t(key);
                errEl.style.display = 'block';
            };
            const done = (result) => {
                modal.remove();
                resolve(result);
            };
            modal.querySelector('#_identityProtectOk').onclick = () => {
                if (!pw.value) { fail('identity_protect_required'); return; }
                if (pw.value !== pw2.value) { fail('identity_protect_mismatch'); return; }
                done({ action: 'protect', password: pw.value, algorithm: algorithm() });
            };
            // A1 (2026-09-18 audit): skipping mints the UNENCRYPTED key that
            // equals the authorized_keys entry — the skip button stays
            // disabled until the risk acknowledgement above is ticked.
            const skipBtn = modal.querySelector('#_identityProtectSkip');
            modal.querySelector('#_identityProtectAck').addEventListener('change', (e) => {
                skipBtn.disabled = !e.target.checked;
            });
            skipBtn.onclick = () => done({ action: 'skip', algorithm: algorithm() });
            pw.addEventListener('keydown', (e) => {
                if (e.key === 'Enter') pw2.focus();
            });
            pw2.addEventListener('keydown', (e) => {
                if (e.key === 'Enter') modal.querySelector('#_identityProtectOk').click();
            });
            setTimeout(() => pw.focus(), 100);
        });
    }

    // Initialize crypto after a login.
    // - If an unprotected identity exists in localStorage → load directly.
    // - If an encrypted identity exists → attempt unlock with the password.
    // - If nothing exists → first run: ask whether to protect the new key
    //   with a passphrase (R13e), then create it encrypted or plain.
    //
    // The encrypted-identity path is preserved for users who explicitly opted
    // in via Settings (or for legacy deployments). Skipping protection keeps
    // the "one login = done" behavior — but it is now an explicit, informed
    // choice instead of a silent default.
    // `isStale` (optional): a login-flow validity probe. Every await that
    // can outlive the flow (the protection prompt can sit open for
    // minutes, KDF/keygen take seconds) is followed by a check, and the
    // identity-creating writes are guarded right before they commit — a
    // superseded flow's late initialization must not clobber the newer
    // flow's identity in memory or storage (codex r3).
    async _initCrypto(password, isStale) {
        const revision = this._browserIdentityVersion();
        const stale = () => this._browserIdentityVersion() !== revision || isStale?.();
        const assertFresh = () => {
            if (stale()) {
                throw new Error('login flow superseded');
            }
        };
        const stored = localStorage.getItem('omt_identity');
        if (stored) {
            const data = JSON.parse(stored);
            if (data.public_key && !data._pending) {
                if (data.encrypted === false) {
                    // Already unprotected — just load into memory.
                    this._loadIdentity();
                } else {
                    // Legacy/opt-in encrypted identity — unlock with password.
                    await this._unlockIdentity(password, stale);
                    assertFresh();
                }
                return;
            }
        }
        // No existing identity — ask once how to protect it before creating.
        if (!this._getClientName()) {
            this._setClientName((this._username || 'user') + '@browser');
        }
        const choice = await this._promptIdentityProtection();
        assertFresh();
        if (choice && choice.action === 'protect' && choice.password) {
            await this._createProtectedIdentity(choice.password, null, stale, choice.algorithm);
            return;
        }
        await this._createIdentity(null, stale, choice?.algorithm);
    }

    get cryptoReady() {
        return this._cryptoReady === true || this._nativeIdentityBridge === true;
    }

    // Classify a native identity error into a stable reason (issue #227):
    //   'passphrase_required' — key file is encrypted and must be unlocked
    //   'passphrase_invalid'  — the entered passphrase did not decrypt it
    //   'key_unavailable'     — file missing / unreadable / not a valid key
    // Returns null for anything else (bridge unavailable, unknown failure).
    // New omtn returns the stable codes (`passphrase_required`,
    // `passphrase_invalid`, `key_file_unavailable: …`, `key_file_invalid: …`);
    // the `includes('passphrase')` branch keeps old omtn builds working.
    _classifyIdentityError(e) {
        const msg = typeof e === 'string'
            ? e
            : (e && typeof e.message === 'string' ? e.message : '');
        if (msg === 'passphrase_invalid') return 'passphrase_invalid';
        if (msg.startsWith('key_file_unavailable:') || msg.startsWith('key_file_invalid:')) {
            return 'key_unavailable';
        }
        if (msg === 'passphrase_required' || msg.includes('passphrase')) return 'passphrase_required';
        // B2-a (contract connection-keys-b2a.md §1.4): native binding-table
        // errors. These are REAL failures — callers must surface them, never
        // map them to "no identity key" (contract §2: 普通 IPC 失败 ≠ 旧 native).
        // Native emits BOTH bare codes (identity_registry.rs) and
        // "code: detail" forms (resolve_target_with) — match both.
        for (const [code, cls] of [
            ['identity_binding_changed', 'binding_changed'],
            ['identity_context_required', 'context_required'],
            ['identity_key_not_found', 'key_not_found'],
            ['identity_key_changed', 'key_changed'],
        ]) {
            if (msg === code || msg.startsWith(code + ':') || msg.startsWith(code + ' ')) {
                return cls;
            }
        }
        // issue #16 W5-04 (codex round 2): native refuses a second attempt
        // for a key whose unlock is still running. Not a wrong passphrase —
        // never re-ask for one, never swallow it into "no identity".
        if (msg.startsWith('unlock_busy')) return 'busy';
        return null;
    }

    // Native refusals that reach the UI carry a stable snake_case code
    // (`code: detail`). The code picks the translated sentence and the detail
    // rides in it; anything else comes back as it arrived (issue #16, codex
    // round 2: the plan-intake refusals used to surface as raw English).
    _nativeErrorText(e) {
        const msg = typeof e === 'string'
            ? e
            : (e && typeof e.message === 'string' ? e.message : String(e || ''));
        const cut = msg.indexOf(':');
        const code = cut > 0 ? msg.slice(0, cut) : msg;
        const detail = cut > 0 ? msg.slice(cut + 1).trim() : '';
        const key = {
            authorized_pubkey_invalid: 'native_error_authorized_pubkey_invalid',
            device_name_invalid: 'native_error_device_name_invalid',
            server_url_not_allowed: 'native_error_server_url_not_allowed',
            key_file_unpicked: 'native_error_key_file_unpicked',
            key_file_unsupported_path: 'native_error_key_file_unsupported_path',
            // issue #16 W5-05 (codex round 3): the release-catalog address
            // refusals of installer_metainfo_verify.
            metainfo_url_invalid: 'native_error_metainfo_url_invalid',
            metainfo_url_not_https: 'native_error_metainfo_url_not_https',
            metainfo_url_has_credentials: 'native_error_metainfo_url_has_credentials',
            metainfo_url_has_fragment: 'native_error_metainfo_url_has_fragment',
            metainfo_url_bad_file: 'native_error_metainfo_url_bad_file',
            metainfo_url_has_query: 'native_error_metainfo_url_has_query',
            metainfo_url_untrusted_source: 'native_error_metainfo_url_untrusted_source',
        }[code];
        return key ? this.t(key, { detail }) : msg;
    }

    // Any error that must STOP an identity-gated flow (rename/authorize
    // submission): typed unlock errors (cancel, key file, binding table)
    // and the bare native binding-table codes. Callers MUST NOT fall back
    // to unsigned submission on any of these.
    _isIdentityFlowError(e) {
        return this._isIdentityUnlockError(e) || this._classifyIdentityError(e) !== null;
    }

    // Typed unlock failure (issue #227). Callers check
    // `e.name === 'IdentityUnlockError'` to stop the operation with a clear
    // message instead of the old null → misleading fallback behavior.
    // reason: 'cancelled' | 'key_unavailable' | 'bridge'
    _identityUnlockError(reason, detail) {
        const message = detail
            || (reason === 'cancelled' ? this.t('identity_unlock_cancelled') : reason);
        const err = new Error(message);
        err.name = 'IdentityUnlockError';
        err.reason = reason;
        return err;
    }

    _isIdentityUnlockError(e) {
        return !!(e && e.name === 'IdentityUnlockError');
    }

    _cacheTauriPubkey(pubkeySsh) {
        if (!pubkeySsh) return;
        try {
            this._userKeyPub = this._connectionPublicKey(pubkeySsh).raw;
        } catch (_) {}
    }

    // ── B2-a device identity capture (contract §1.2/§1.3, gitea#5) ──────
    // One capture per operation: AUTH / rename / authorize / reconnect read
    // the device's effective key AND version from the native registry, take
    // the pubkey through THAT keyRef, and sign with the same snapshot. The
    // global `_userKeyPub` degrades to a pure display cache.

    // Verified account context. ONLY a successful /auth/status installs it;
    // logout, a service switch or a failed re-verification tears it down.
    // The generation counter makes a late /auth/status reply unable to
    // re-arm a context that was torn down meanwhile (codex step-3 design).
    _identityAccountCtx = null; // { userId, baseUrl } | null
    _identityAccountCtxGen = 0;
    _identityRegistryCapability = 'unprobed'; // 'supported' | 'missing' | 'failed'
    _identityRegistryChangedBound = false;

    _identityApiBaseUrl() {
        const raw = this._serverUrl
            || ((typeof location !== 'undefined' ? location.origin : '')
                + (typeof this._deducedPrefix === 'function' ? this._deducedPrefix() : ''));
        return String(raw || '').replace(/\/+$/, '');
    }

    _setVerifiedAccountContext(userId) {
        this._identityAccountCtx = {
            userId: String(userId),
            baseUrl: this._identityApiBaseUrl(),
        };
        this._identityAccountCtxGen++;
    }

    _clearVerifiedAccountContext() {
        this._identityAccountCtx = null;
        this._identityAccountCtxGen++;
    }

    // Registry read + capability probe. Command MISSING (old native/mobile)
    // degrades to null — the legacy single-key path. A RUNTIME failure
    // (config corrupt etc.) is NOT "old native": it returns null too but
    // records 'failed' so callers can tell the states apart (contract §2:
    // 普通 IPC 失败 ≠ 旧 native).
    async _identityRegistry(profileId = null) {
        if (!(this._nativeIdentityBridge || this._isTauri)) return null;
        const invoke = this._shellInvoke();
        if (typeof invoke !== 'function') return null;
        try {
            const view = await invoke('identity_key_registry', profileId ? { profileId } : {});
            this._identityRegistryCapability = 'supported';
            return view;
        } catch (e) {
            const msg = String((e && e.message) || e || '');
            // Contract §2: ONLY a clearly absent command is "old native".
            // Real native errors carry a ": detail" suffix (config corrupt,
            // migration file errors, key-file problems) — those are runtime
            // failures and must propagate; treating a broken registry as no
            // registry would silently downgrade to the auto key. Generic
            // unknown-command shapes carry NO detail part. Tauri v2 rejects
            // an unregistered (or ACL-undeliverable) command with the fixed
            // phrase "not allowed by ACL" (observed on omtn-android,
            // 2026-09-16 acceptance rig; omtn-desktop main.rs pins the same
            // shape) — same "no such capability here" meaning, so it
            // degrades to legacy too. Match the FULL tauri phrase, not a
            // bare "not allowed", so business errors never land here.
            const looksStructured = msg.includes(': ');
            const looksMissing = !looksStructured
                && /not found|not allowed by ACL|unrecognized|unknown (command|method)|no method|missing/i.test(msg);
            if (looksMissing) {
                this._identityRegistryCapability = 'missing';
                return null;
            }
            this._identityRegistryCapability = 'failed';
            throw e;
        }
    }

    get _identityRegistrySupported() {
        return this._identityRegistryCapability === 'supported';
    }

    // Wire the native refresh signal (payload-free). Timeliness only: a
    // page that misses it still fails closed on native version checks.
    async _bindIdentityRegistryChanged() {
        if (this._identityRegistryChangedBound) return;
        const listen = typeof window !== 'undefined'
            && window.__TAURI__ && window.__TAURI__.event
            && window.__TAURI__.event.listen;
        if (typeof listen !== 'function') return;
        this._identityRegistryChangedBound = true;
        try {
            await listen('identity-registry-changed', () => {
                this._identityRegistryChangedGen = (this._identityRegistryChangedGen || 0) + 1;
            }, { target: window.__omtEventTarget && window.__omtEventTarget() });
        } catch (_) {
            this._identityRegistryChangedBound = false;
        }
    }

    // The (keyId, version) the device resolves to RIGHT NOW, or null when
    // the environment has no registry. Throws nothing — callers decide.
    async _identityEffectiveNow(scope, deviceId) {
        const registry = await this._identityRegistry();
        if (!registry || !scope) return null;
        const IK = (typeof window !== 'undefined' && window.__omtIdentityKeys) || null;
        if (!IK) return null;
        return IK.resolveEffectiveIdentity(registry, scope, deviceId);
    }

    async _identityScopeOrNull() {
        const ctx = this._identityAccountCtx;
        if (!ctx) return null;
        const IK = (typeof window !== 'undefined' && window.__omtIdentityKeys) || null;
        if (!IK) return null;
        try {
            return await IK.deriveScope(ctx.baseUrl, ctx.userId);
        } catch (_) {
            return null;
        }
    }

    async _workspaceIdentityContext(profileId, deviceId) {
        const profile = this._workspaceProfiles?.find(item => item.id === profileId);
        const identities = window.__omtIdentityKeys;
        if (!profile || !identities || !deviceId) throw new Error('workspace identity context unavailable');
        if (profile.direct_device) return { profileId, global: true };
        const account = await this._workspaceServerRequest(profile, 'GET', '/auth/status');
        if (!account?.user_id) throw new Error('profile needs sign-in');
        const scope = await identities.deriveScope(profile.web_base_url, account.user_id);
        const registry = await this._identityRegistry(profileId);
        if (!registry) throw new Error('workspace identity registry unavailable');
        const { keyId, effectiveVersion } = identities.resolveEffectiveIdentity(registry, scope, deviceId);
        return { profileId, scope, deviceId, keyId, bindingVersion: effectiveVersion };
    }

    async _captureWorkspaceDeviceIdentity(profileId, wireDeviceId, actionCtx) {
        const keyRef = await this._workspaceIdentityContext(profileId, wireDeviceId);
        const pubkeySsh = await this._getIdentityPublicKeySSH(keyRef, actionCtx);
        if (!pubkeySsh) throw new Error('workspace identity key unavailable');
        return { ...keyRef, keyRef: { ...keyRef, deviceId: keyRef.deviceId || wireDeviceId }, pubkeySsh,
            deviceId: wireDeviceId };
    }

    async _captureDeviceIdentity(deviceId, actionCtx = null) {
        // Pin the account context BEFORE the first await (r3 R3-2): a login
        // switch during the registry query must never let the operation
        // complete under the NEW account.
        const ctx = this._identityAccountCtx;
        const ctxGen = this._identityAccountCtxGen;
        await this._bindIdentityRegistryChanged();
        let registry = null;
        try {
            registry = await this._identityRegistry();
        } catch (e) {
            // A registry runtime failure is NOT "no registry" (r2 R2-2):
            // downgrade would push binding-table devices onto the legacy
            // path. Surface it as a stop-everything identity error.
            throw this._identityUnlockError('key_unavailable',
                this.t('identity_key_unavailable', { detail: String((e && e.message) || e) }));
        }
        if (!registry) return null; // browser / old native / mobile: legacy path
        if (this._identityAccountCtx !== ctx || this._identityAccountCtxGen !== ctxGen) {
            throw this._identityUnlockError('context_required',
                this.t('identity_error_context_required', {}));
        }

        // F5 (review r1): an EMPTY device id would resolve to whatever the
        // default follower identity is — silently bypassing the device's
        // own override. Without a concrete device mapping, STOP; the caller
        // retries once the session/device list provides one.
        const deviceIdStr = String(deviceId ?? '').trim();
        if (!deviceIdStr) {
            throw this._identityUnlockError('context_required',
                this.t('identity_error_context_required', {}));
        }

        // F4 (review r1): ctx/ctxGen were pinned before the first await —
        // every stage below re-verifies against them.
        const IK = (typeof window !== 'undefined' && window.__omtIdentityKeys) || null;
        const hasBindings = !!(registry.bindings
            && Object.keys(registry.bindings).length > 0);
        const scope = await this._identityScopeOrNull();
        if (!scope || !IK) {
            // Without a verified account we cannot derive the scope. No
            // bindings → native accepts the context-free call → legacy path.
            // Bindings present → the context-free call would be REFUSED
            // (identity_context_required); surface the recovery entry
            // instead of a misleading "no identity key" (contract §2).
            if (hasBindings) {
                throw this._identityUnlockError('context_required',
                    this.t('identity_error_context_required', {}));
            }
            return null;
        }

        const eff = IK.resolveEffectiveIdentity(registry, scope, deviceIdStr);
        const keyRef = {
            scope,
            deviceId: deviceIdStr,
            keyId: eff.keyId, // null = pure-auto; native keeps it single-key
            bindingVersion: eff.effectiveVersion,
        };
        let pubkeySsh = null;
        try {
            pubkeySsh = await this._getIdentityPublicKeySSH(keyRef, actionCtx);
        } catch (e) {
            // Registry mode: an unknown read failure must STOP the flow —
            // a raw error would fall through callers into the unsigned
            // fallback (r3 R3-1). Typed identity errors pass through.
            if (!this._isIdentityFlowError(e)) {
                throw this._identityUnlockError('key_unavailable',
                    this.t('identity_key_unavailable', { detail: String((e && e.message) || e) }));
            }
            throw e;
        }
        if (!pubkeySsh) {
            // Registry-capable but the read came back "no identity" — an
            // unknown native failure. Legacy degradation would silently
            // bypass the binding table (r2 R2-2).
            throw this._identityUnlockError('key_unavailable',
                this.t('identity_key_unavailable', { detail: 'native identity read failed' }));
        }
        if (this._identityAccountCtx !== ctx || this._identityAccountCtxGen !== ctxGen) {
            throw this._identityUnlockError('context_required',
                this.t('identity_error_context_required', {}));
        }

        // 索引一致性：页面派生的 keyId 必须与登记项一致（截断冲突/拿错钥匙
        // 挡在 IPC 前）；PureAuto（keyId=null）跳过——派生值不冒充登记 ID。
        if (eff.keyId != null) {
            const ok = await IK.verifyRegistryEntry(registry, eff.keyId, pubkeySsh);
            if (this._identityAccountCtx !== ctx || this._identityAccountCtxGen !== ctxGen) {
                // The account changed while the hash was computed — the
                // snapshot would carry the OLD scope (r2 R2-3).
                throw this._identityUnlockError('context_required',
                    this.t('identity_error_context_required', {}));
            }
            if (!ok) {
                throw this._identityUnlockError('key_not_found',
                    this.t('identity_error_key_not_found', {}));
            }
        }
        const pubkeyRaw = (() => {
            try {
                return this._ed25519RawFromOpenSshPublicKey(pubkeySsh);
            } catch (_) {
                return null;
            }
        })();
        return {
            keyRef,
            scope,
            deviceId: deviceIdStr,
            keyId: eff.keyId,
            bindingVersion: eff.effectiveVersion,
            source: eff.source,
            pubkeySsh,
            pubkeyRaw,
            capturedGen: this._identityRegistryChangedGen || 0,
            // Account generation at capture time — freshness and submit
            // gates compare it against the CURRENT generation, so a logout
            // or re-login invalidates in-flight operations even for the
            // same account (r3 R3-2).
            accountGen: ctxGen,
        };
    }

    // True when the snapshot still resolves to the same (keyId, version).
    // Fail-closed whenever a registry-capable snapshot cannot be re-checked
    // (runtime failure, missing scope, cleared account): installing session
    // state on an UNVERIFIABLE snapshot is how stale keys resurrect. Only a
    // genuinely registry-less environment (legacy paths) returns true.
    async _identitySnapshotCurrent(snap) {
        if (snap?.keyRef?.profileId) {
            try {
                const current = await this._workspaceIdentityContext(snap.keyRef.profileId, snap.deviceId);
                return current.scope === snap.keyRef.scope && current.keyId === snap.keyRef.keyId
                    && current.bindingVersion === snap.keyRef.bindingVersion;
            } catch (_) { return false; }
        }
        if (!snap || !snap.scope) return true;
        if (!this._identityAccountCtx) return false;
        // R4-2: pin the account BEFORE the first await and re-claim it
        // after EVERY await — a scope computed under account A must never
        // be judged by account B. The snapshot's ACCOUNT generation must
        // also still be the current one: logout, or even a re-login of the
        // same account, invalidates operations captured earlier
        // (r3 R2-3 repro 2 / R3-2).
        const ctx = this._identityAccountCtx;
        const ctxGen = this._identityAccountCtxGen;
        if (snap.accountGen == null) {
            // A scoped snapshot without an account generation predates the
            // generation discipline — refuse it (r4 R4-3).
            return false;
        }
        if (snap.accountGen !== ctxGen) {
            return false;
        }
        const curScope = await this._identityScopeOrNull();
        if (this._identityAccountCtx !== ctx || this._identityAccountCtxGen !== ctxGen) {
            return false;
        }
        if (curScope !== snap.scope) return false;
        let now = null;
        try {
            now = await this._identityEffectiveNow(snap.scope, snap.deviceId);
        } catch (_) {
            return false;
        }
        if (this._identityAccountCtx !== ctx || this._identityAccountCtxGen !== ctxGen) {
            return false;
        }
        if (snap.accountGen != null && snap.accountGen !== this._identityAccountCtxGen) {
            return false;
        }
        if (!now) return false;
        return now.keyId === snap.keyId && now.effectiveVersion === snap.bindingVersion;
    }

    // ── B2-b (gitea#5): unlock prompt coordinator (issue 约束 4) ──────
    // 移动端没有桌面的 native 注入协调（桌面并发弹窗由 omtn-desktop 的
    // 注入拦截在旧 omta 兼容路径解决）——并发解锁的合并与排队放在页面层，
    // 对桌面 registry 模式同样生效（桌面注入不与这里冲突）：
    //   - 同 keyId 并发合并为一次输入：等待者直接复用先行者解锁返回的
    //     pubkey（keyId 由公钥派生，同 keyId 即同公钥；native 的解锁槽位
    //     按 keyId 缓存，等待者后续签名直接命中，无需再 invoke）。
    //   - 异 keyId 排队：同一时刻最多弹一个口令 prompt（串行链）。
    //   - 取消互不影响：先行者取消只拒绝它自己的调用；等待者接管 prompt
    //     自己再问一次，不继承 IdentityUnlockError('cancelled')。
    _identityUnlockInFlight = null; // Map<coordinatorKey, Promise<pubkeySsh>>
    _identityUnlockChain = null;    // Promise — 串行化不同 key 的 prompt

    _identityUnlockCoordinatorKey(keyRef) {
        const profile = keyRef?.profileId ? keyRef.profileId + ':' : '';
        if (keyRef?.keyId) return profile + 'key:' + keyRef.keyId;
        if (keyRef?.global) return profile + 'global';
        return profile + 'default';
    }

    // Interactive unlock of a passphrase-protected native identity key
    // (issue #227). Re-prompts on empty/wrong passphrase; rejects with
    // IdentityUnlockError('cancelled') when the user dismisses the prompt.
    // Resolves with the unlocked pubkey in OpenSSH format. `actionCtx`
    // ({ key, vars }) labels the prompt with the operation that needs the key.
    async _unlockIdentityInteractive(actionCtx, keyRef = null) {
        const invoke = this._shellInvoke();
        if (typeof invoke !== 'function') {
            throw this._identityUnlockError('bridge', 'native identity bridge unavailable');
        }
        // Key-file context for the prompt body. Old omtn lacks the command —
        // degrade to a pathless copy instead of failing (no OMTN_CONTRACT bump,
        // same rule as export_identity_private_jwk). The key-info query
        // carries the same keyRef so the prompt describes the key THIS
        // operation will use, not whatever the default resolves to now.
        const fwdRef = keyRef && typeof keyRef === 'object'
            && ('scope' in keyRef || 'deviceId' in keyRef || 'global' in keyRef)
            ? keyRef : null;
        let keyPath = '';
        let keyFingerprint = '';
        let keyEncrypted = null;
        try {
            const info = await invoke('get_identity_key_info',
                fwdRef ? { keyRef: fwdRef } : {});
            if (info && info.path) keyPath = String(info.path);
            if (info && info.fingerprint) keyFingerprint = String(info.fingerprint);
            if (info && typeof info.encrypted === 'boolean') keyEncrypted = info.encrypted;
        } catch (_) { /* old omtn: no key-info command */ }
        const ctx = actionCtx || {};
        let body = this.t('unlock_identity_body', {
            action: this.t(ctx.key || 'unlock_identity_action_default', ctx.vars || {}),
            path: keyPath || this.t('unlock_identity_no_path'),
        });
        // B2-b: the prompt names the key (fingerprint) and, for a device
        // override, which device the operation is for（issue「解锁提示」
        // 要求：key 来源与目标设备）.
        if (keyFingerprint) {
            body += '\n' + this.t('unlock_identity_fingerprint', { fingerprint: keyFingerprint });
        }
        if (fwdRef && fwdRef.deviceId) {
            body += '\n' + this.t('unlock_identity_for_device', { device: String(fwdRef.deviceId) });
        }
        // 契约 b2b §1.3/§4：无口令 key（明文文件）没有口令可输——native 对
        // 明文 key 不会 passphrase_required，这里只是把「状态漂移」挡成明确
        // 报错，绝不弹一个要求输入不存在口令的框。
        if (keyEncrypted === false) {
            throw this._identityUnlockError('key_unavailable',
                this.t('unlock_identity_not_protected', {}));
        }
        // Coordinator: same-key waiters share ONE input; different keys queue.
        const ck = this._identityUnlockCoordinatorKey(fwdRef);
        if (!this._identityUnlockInFlight) this._identityUnlockInFlight = new Map();
        // archive#31: merge/queue waits are waits for a HUMAN (the leader's
        // or the predecessor's passphrase input) — callers may suspend their
        // connect budget for the interval via actionCtx.onUserWait.
        const userWait = (actionCtx && typeof actionCtx.onUserWait === 'function')
            ? actionCtx.onUserWait : null;
        // codex P2: a merge shares the LEADER's invocation — including its
        // per-request failures. binding_changed means the LEADER's keyRef
        // snapshot went stale mid-flight; THIS caller's own snapshot may
        // still be valid, so one self-retry (own prompt, own keyRef) is
        // taken before believing the error. Everything else propagates.
        let retriedStale = false;
        for (;;) {
            const inflight = this._identityUnlockInFlight.get(ck);
            if (!inflight) break;
            const stopMergeWait = userWait ? userWait('identity-unlock') : null;
            try {
                const pubkeySsh = await inflight;
                if (!fwdRef?.profileId) this._cacheTauriPubkey(pubkeySsh);
                return pubkeySsh;
            } catch (e) {
                const wasCancelled = this._isIdentityUnlockError(e) && e.reason === 'cancelled';
                // The prompt loop throws binding-table errors RAW (not
                // typed) — classify the way it does.
                const wasStale = this._classifyIdentityError(e) === 'binding_changed';
                if (wasCancelled || (wasStale && !retriedStale)) {
                    if (wasStale) retriedStale = true;
                    // 先行者取消/快照过期：重查在飞表再决定——多个等待者
                    // 时第一个重查的同步建新 prompt 并入表，其余循环后
                    // 合并到它，「同 keyId 合并为一次输入」对取消接管同
                    // 样成立（SAR P3-1）。
                    continue;
                }
                throw e;
            } finally {
                stopMergeWait?.();
            }
        }
        const mine = (async () => {
            const prev = this._identityUnlockChain || Promise.resolve();
            let release;
            this._identityUnlockChain = new Promise((r) => { release = r; });
            const stopQueueWait = userWait ? userWait('identity-unlock') : null;
            try {
                await prev.catch(() => {});
                // Reached the head of the queue — the key-info query and the
                // prompt loop below own their own wait intervals now.
                stopQueueWait?.();
                return await this._identityUnlockPromptLoop(invoke, fwdRef, body, userWait);
            } finally {
                stopQueueWait?.();
                release();
            }
        })();
        this._identityUnlockInFlight.set(ck, mine);
        mine.catch(() => {}); // 等待者可能不存在（无人合并）— 防 unhandled rejection
        try {
            const pubkeySsh = await mine;
            if (!fwdRef?.profileId) this._cacheTauriPubkey(pubkeySsh);
            return pubkeySsh;
        } finally {
            if (this._identityUnlockInFlight.get(ck) === mine) {
                this._identityUnlockInFlight.delete(ck);
            }
        }
    }

    // The prompting loop proper (runs under the coordinator's queue): empty
    // input stays in the dialog; passphrase_invalid re-prompts; the
    // non-retryable classes (key_file_invalid etc.) throw without asking
    // again (contract b2b §1.3 — a structurally damaged container must not
    // become an infinite re-prompt).
    async _identityUnlockPromptLoop(invoke, fwdRef, body, userWait = null) {
        let hint = '';
        for (;;) {
            // archive#31: the passphrase dialog is a user wait — suspend the
            // connect budget while it is up; the unlock IPC below it is
            // machine work and stays on the clock.
            const stopPromptWait = userWait ? userWait('identity-unlock') : null;
            let passphrase;
            try {
                passphrase = await this.showPrompt(
                    this.t('unlock_identity_title'),
                    hint ? hint + '\n' + body : body,
                    { type: 'password' }
                );
            } finally {
                // codex review F5: a throw/reject from showPrompt must not
                // leak the wait token (it would pin the budget suspended).
                stopPromptWait?.();
            }
            // Cancel button / overlay click resolve null — stop the operation.
            if (passphrase === null || passphrase === undefined) {
                throw this._identityUnlockError('cancelled');
            }
            // Empty input stays in the dialog instead of counting as cancel.
            if (!passphrase) {
                hint = this.t('unlock_identity_empty');
                continue;
            }
            let pubkeySsh;
            try {
                pubkeySsh = await invoke('unlock_identity',
                    fwdRef ? { passphrase, keyRef: fwdRef } : { passphrase });
            } catch (e) {
                const cls = this._classifyIdentityError(e);
                if (cls === 'passphrase_invalid') {
                    hint = this.t('unlock_identity_retry');
                    continue;
                }
                if (cls === 'busy') {
                    throw this._identityUnlockError('busy', this.t('unlock_identity_busy'));
                }
                if (cls === 'key_unavailable') {
                    const detail = typeof e === 'string'
                        ? e
                        : (e && typeof e.message === 'string' ? e.message : String(e));
                    throw this._identityUnlockError('key_unavailable',
                        this.t('identity_key_unavailable', { detail }));
                }
                throw e;
            }
            return pubkeySsh;
        }
    }

    // Sign arbitrary data with the browser's Ed25519 identity private key.
    // Returns Uint8Array(64) signature.
    async _signWithIdentity(data, keyRef = null) {
        if (this._nativeIdentityBridge || this._isTauri) {
            // R4-1: the WHOLE native sign flow is wrapped for registry-mode
            // callers — bridge loss, the first sign, the interactive unlock
            // and the post-unlock re-sign convert unknown runtime errors to
            // typed stop-everything errors; raw errors would fall through
            // callers into unsigned submission. Legacy (no keyRef) callers
            // keep the raw error contract.
            const run = async () => {
                const invoke = this._shellInvoke();
                if (typeof invoke !== 'function') {
                    throw new Error('native identity bridge unavailable');
                }
                const payload = Array.from(data instanceof Uint8Array ? data : new Uint8Array(data));
                const params = keyRef ? { data: payload, keyRef } : { data: payload };
                try {
                    const result = await invoke('sign_with_identity', params);
                    return new Uint8Array(result);
                } catch (e) {
                    // #227: a gated intent past the idle window refuses to
                    // sign. Offer an explicit re-unlock and retry once — the
                    // retry re-enters the native confirm gate itself, and
                    // re-signs under the SAME snapshot (contract §1.2).
                    const msg = typeof e === 'string'
                        ? e
                        : (e && typeof e.message === 'string' ? e.message : '');
                    if (!msg.includes('identity locked after idle')) throw e;
                    await this._unlockIdentityInteractive(
                        { key: 'unlock_identity_action_sign' }, keyRef);
                    const result = await invoke('sign_with_identity', params);
                    return new Uint8Array(result);
                }
            };
            try {
                return await run();
            } catch (e) {
                if (keyRef && !this._isIdentityFlowError(e)) {
                    throw this._identityUnlockError('key_unavailable',
                        this.t('identity_key_unavailable',
                            { detail: String((e && e.message) || e) }));
                }
                throw e;
            }
        }
        if (!this._identity) throw new Error('Identity not initialized');
        const jwk = this._identity.privateKeyJwk;
        const p384 = jwk?.kty === 'EC' && jwk.crv === 'P-384';
        const privateKey = await crypto.subtle.importKey(
            'jwk',
            jwk,
            p384 ? { name: 'ECDSA', namedCurve: 'P-384' } : 'Ed25519',
            false,
            ['sign']
        );
        const sig = await crypto.subtle.sign(p384 ? { name: 'ECDSA', hash: 'SHA-384' } : 'Ed25519', privateKey, data);
        return new Uint8Array(sig);
    }

    // Get the browser's Ed25519 public key in OpenSSH format ("ssh-ed25519 AAAA...").
    // Returns null if identity not initialized.
    //
    // `actionCtx` ({ key, vars }) labels the unlock prompt with the operation
    // that needs the key (issue #227). Cancelling the prompt and key-file
    // failures reject with IdentityUnlockError — callers handle it by name
    // (err.message is already localized); only unknown failures return null.
    async _getIdentityPublicKeySSH(keyRefOrActionCtx = null, actionCtx = null) {
        if (this._nativeIdentityBridge || this._isTauri) {
            const invoke = this._shellInvoke();
            if (typeof invoke !== 'function') {
                console.warn('native identity bridge unavailable');
                return null;
            }
            // B2-a: one parameter slot, two eras. A keyRef (scope/deviceId/
            // global fields) is the operation snapshot contract §1.3 asks us
            // to forward UNTOUCHED; the legacy actionCtx ({key,...}) only
            // labels the prompt and must NOT reach native.
            const isKeyRef = !!keyRefOrActionCtx && typeof keyRefOrActionCtx === 'object'
                && ('scope' in keyRefOrActionCtx || 'deviceId' in keyRefOrActionCtx
                    || 'global' in keyRefOrActionCtx);
            const hintCtx = actionCtx
                || (!isKeyRef ? keyRefOrActionCtx : null);
            const params = isKeyRef ? { keyRef: keyRefOrActionCtx } : {};
            let pubkeySsh;
            try {
                pubkeySsh = await invoke('get_identity_pubkey_ssh', params);
                if (!keyRefOrActionCtx?.profileId) this._cacheTauriPubkey(pubkeySsh);
                return pubkeySsh;
            } catch (e) {
                const cls = this._classifyIdentityError(e);
                if (cls === 'passphrase_required' || cls === 'passphrase_invalid') {
                    return await this._unlockIdentityInteractive(hintCtx, keyRefOrActionCtx);
                }
                if (cls === 'key_unavailable') {
                    const detail = typeof e === 'string'
                        ? e
                        : (e && typeof e.message === 'string' ? e.message : String(e));
                    throw this._identityUnlockError('key_unavailable',
                        this.t('identity_key_unavailable', { detail }));
                }
                if (cls === 'binding_changed' || cls === 'context_required'
                    || cls === 'key_not_found' || cls === 'key_changed') {
                    // Contract §2: these must reach the page with their
                    // recovery entry — swallowing them into "no identity"
                    // would silently re-pair with another key.
                    const keyMap = {
                        binding_changed: 'identity_error_binding_changed',
                        context_required: 'identity_error_context_required',
                        key_not_found: 'identity_error_key_not_found',
                        key_changed: 'identity_key_unavailable',
                    };
                    throw this._identityUnlockError(cls, this.t(keyMap[cls],
                        cls === 'key_changed' ? { detail: String(e?.message || e) } : {}));
                }
                console.warn('Identity key not available:', e);
                return null;
            }
        }
        if (!this._identity) return null;
        // Append the (editable) client name as the SSH comment so a copied key stays identifiable
        // on the target machine. Native-bridge identities already carry their own comment.
        return this._identityPublicKeyWithClientName();
    }
    _shellInvoke() {
        const shellBridge = window.__omtShellBridge || null;
        if (shellBridge && typeof shellBridge.invokeCommand === 'function') {
            return shellBridge.invokeCommand(window);
        }
        if (typeof window.__OMT_SHELL_INVOKE__ === 'function') {
            return window.__OMT_SHELL_INVOKE__;
        }
        const invoke = window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke;
        return typeof invoke === 'function' ? invoke : null;
    }
