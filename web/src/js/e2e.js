    // ── E2E Encryption ─────────────────────────────────────────
    // Browser ↔ omtc AES-256-GCM encrypted transport.
    // State is stored per-session in this._e2e (lazy-initialized map).
    _e2eRekeyReplyTimeoutMs = 2000;

    // TOFU trust decisions (first_seen / match / changed ceremonies) are
    // serialized through this queue. The ceremony modal is a page-global
    // singleton: N sessions reconnecting after one omtc key rotation used to
    // race N ceremonies, each later modal REMOVING the earlier dialog and
    // leaving its promise pending forever (wedged sessions), and each
    // accepted twin burning another rolling-cap slot (one rotation counted
    // N times across tabs). Serializing here also makes every waiter re-read
    // known_hosts fresh, so a session queued behind the twin that already
    // accepted resolves as a plain `match` — no second prompt, no second
    // IndexedDB acceptance record.
    __tofuDecisionQueue = Promise.resolve();

    // The trust ceremony currently awaiting a user verdict, pinned to the
    // handshake that opened it: { deviceId, verifiedPubkeyRawB64, invalidate }.
    // A later AUTH proof for the same device under a DIFFERENT identity key
    // must terminate it — the ceremony's object is no longer that device's
    // current key, so its verdict can neither pin the old key nor let the old
    // handshake proceed (issue #210 S1).
    _e2eActiveTofuCeremony = null;

    // Get or create E2E sessions map (lazy init).
    get _e2e() {
        if (!this.__e2eSessions) this.__e2eSessions = {};
        return this.__e2eSessions;
    }

    // Load @noble/curves x25519 (from vendored bundle, not a CDN — #56).
    async _e2eGetX25519() {
        if (this._x25519) return this._x25519;
        try {
            const mod = (typeof window !== 'undefined' && window.__omtNobleEd25519) || null;
            if (!mod || !mod.x25519) throw new Error('noble-ed25519 vendor not loaded');
            this._x25519 = mod.x25519;
            return this._x25519;
        } catch (e) {
            console.warn('E2E: failed to load vendored noble-ed25519:', e);
            return null;
        }
    }

    // Load @noble/curves ed25519 for Ed25519 verify (#53 anchor; vendored per #56).
    async _e2eGetEd25519() {
        if (this._ed25519) return this._ed25519;
        try {
            const mod = (typeof window !== 'undefined' && window.__omtNobleEd25519) || null;
            if (!mod || !mod.ed25519) throw new Error('noble-ed25519 vendor not loaded');
            this._ed25519 = mod.ed25519;
            return this._ed25519;
        } catch (e) {
            console.warn('E2E: failed to load vendored noble-ed25519/ed25519:', e);
            return null;
        }
    }

    // Derive raw 32-byte key bytes from ECDH shared secret via HKDF-SHA256.
    // salt = "omt-v3-transport", info = sessionId (UTF-8).
    // Returns Uint8Array(32) — caller imports as AES-GCM CryptoKey.
    async _e2eDeriveRawKey(sharedSecret, sessionId, versioned = false) {
        const enc = new TextEncoder();
        const keyMaterial = await crypto.subtle.importKey(
            'raw', sharedSecret, 'HKDF', false, ['deriveBits']
        );
        const bits = await crypto.subtle.deriveBits(
            {
                name: 'HKDF',
                hash: 'SHA-256',
                salt: enc.encode(versioned ? 'omt-terminal-auth-v2-x25519' : 'omt-v3-transport'),
                info: enc.encode(this.terminals?.[sessionId]?.wireSessionId || sessionId),
            },
            keyMaterial, 256
        );
        return new Uint8Array(bits);
    }

    // Import raw key bytes as AES-256-GCM CryptoKey.
    async _e2eImportAesKey(rawKeyBytes) {
        return crypto.subtle.importKey(
            'raw', rawKeyBytes, { name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt']
        );
    }

    // Compute key confirmation tag: HMAC-SHA256(transportKey, "omt-v3-key-confirm").
    // transportKey must be raw bytes (Uint8Array).
    async _computeKeyConfirm(transportKey, versioned = false) {
        const key = await crypto.subtle.importKey(
            'raw', transportKey, { name: 'HMAC', hash: 'SHA-256' }, false, ['sign']
        );
        const confirm = await crypto.subtle.sign(
            'HMAC', key, new TextEncoder().encode(versioned ? 'omt-terminal-auth-v2-device' : 'omt-v3-key-confirm')
        );
        return new Uint8Array(confirm);
    }

    // Constant-time comparison of two Uint8Arrays (fixed-length).
    _constantTimeEqual(a, b) {
        if (a.length !== b.length) return false;
        let diff = 0;
        for (let i = 0; i < a.length; i++) {
            diff |= a[i] ^ b[i];
        }
        return diff === 0;
    }

    // Normalize any array-like byte input to a Uint8Array.
    //   Uint8Array  → identity (no copy)
    //   null/undef  → empty Uint8Array
    //   otherwise   → `new Uint8Array(x)` (accepts number[], ArrayBuffer, etc.)
    // Used by the AUTH_REPLY verify path where protobuf decode may hand back
    // plain arrays or Node Buffers depending on the runtime.
    _u8(x) {
        if (x instanceof Uint8Array) return x;
        if (x == null) return new Uint8Array(0);
        return new Uint8Array(x);
    }

    // Decode base64 (with or without padding) to Uint8Array. Used for pinned
    // `pubkey_raw_b64` values stored in known_hosts.
    _b64decode(s) {
        let b64 = String(s || '').replace(/\s+/g, '');
        const pad = b64.length % 4;
        if (pad === 2) b64 += '==';
        else if (pad === 3) b64 += '=';
        const bin = atob(b64);
        const out = new Uint8Array(bin.length);
        for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
        return out;
    }

    // Extract the raw 32-byte Ed25519 key from an OpenSSH public key line.
    // The result is exactly what omtc can compare to authorized_keys and what
    // RenameIntentBody.user_pubkey carries.
    _ed25519RawFromOpenSshPublicKey(publicKeySsh) {
        const parts = String(publicKeySsh || '').trim().split(/\s+/);
        if (parts[0] !== 'ssh-ed25519' || !parts[1]) {
            throw new Error('identity public key is not ssh-ed25519');
        }
        const wire = this._b64decode(parts[1]);
        const view = new DataView(wire.buffer, wire.byteOffset, wire.byteLength);
        let off = 0;
        const readString = () => {
            if (off + 4 > wire.length) throw new Error('truncated OpenSSH key');
            const len = view.getUint32(off, false);
            off += 4;
            if (off + len > wire.length) throw new Error('truncated OpenSSH key');
            const bytes = wire.slice(off, off + len);
            off += len;
            return bytes;
        };
        const alg = new TextDecoder().decode(readString());
        if (alg !== 'ssh-ed25519') {
            throw new Error(`identity public key algorithm mismatch: ${alg}`);
        }
        const raw = readString();
        if (raw.length !== 32) {
            throw new Error(`identity public key raw length ${raw.length} != 32`);
        }
        if (off !== wire.length) {
            throw new Error('identity public key has trailing OpenSSH wire data');
        }
        return raw;
    }

    _connectionPublicKey(publicKeySsh) {
        const [label, encoded] = String(publicKeySsh || '').trim().split(/\s+/);
        if (label === 'ssh-ed25519') {
            return { algorithm: 1, raw: this._ed25519RawFromOpenSshPublicKey(publicKeySsh) };
        }
        if (label !== 'ecdsa-sha2-nistp384' || !encoded) throw new Error('unsupported terminal identity');
        const wire = this._b64decode(encoded);
        const raw = wire.slice(-97);
        const canonical = this._p384OpenSshWire(raw);
        if (!this._constantTimeEqual(wire, canonical)) throw new Error('invalid P-384 OpenSSH key');
        return { algorithm: 2, raw };
    }

    _authBytes(...parts) {
        const data = new Uint8Array(parts.reduce((total, part) => total + part.length, 0));
        let offset = 0;
        for (const part of parts) {
            data.set(part, offset);
            offset += part.length;
        }
        return data;
    }

    _authField(bytes) {
        if (bytes.length > 65535) throw new Error('terminal identity field is too large');
        return this._authBytes(Uint8Array.of(bytes.length >> 8, bytes.length & 255), bytes);
    }

    _p384OpenSshWire(raw) {
        if (raw.length !== 97 || raw[0] !== 4) throw new Error('invalid P-384 point encoding');
        const enc = new TextEncoder();
        return this._authBytes(
            Uint8Array.of(0, 0, 0, 19), enc.encode('ecdsa-sha2-nistp384'),
            Uint8Array.of(0, 0, 0, 8), enc.encode('nistp384'),
            Uint8Array.of(0, 0, 0, 97), raw,
        );
    }

    async _connectionSshFingerprint(algorithm, raw) {
        if (algorithm === 1) return this._ed25519SshFingerprint(raw);
        if (algorithm !== 2) throw new Error('unsupported signature algorithm');
        const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', this._p384OpenSshWire(raw)));
        return `SHA256:${this._b64encode(digest).replace(/=+$/, '')}`;
    }

    _authV2Profile(profile, flight) {
        if (profile?.version !== 2 || profile.flight !== flight
            || ![1, 2].includes(profile.browserSignature)
            || !(profile.deviceSignature === 0 && [1, 4].includes(flight) || [1, 2].includes(profile.deviceSignature))
            || profile.keyExchange !== 1 || profile.aead !== 1 || ![0, 1].includes(profile.authorization)) {
            throw new Error('unsupported terminal identity handshake');
        }
        return Uint8Array.of(2, flight, profile.browserSignature, profile.deviceSignature, 1, 1, profile.authorization);
    }

    _canonicalAuthV2Offer(sid, profile, ecdh, raw, password = null) {
        const enc = new TextEncoder();
        const session = enc.encode(sid);
        const device = enc.encode(profile.deviceId);
        if (session.length < 1 || session.length > 128 || device.length < 1 || device.length > 128
            || ecdh.length !== 32 || raw.length !== (profile.browserSignature === 1 ? 32 : 97)) {
            throw new Error('invalid terminal identity offer');
        }
        const fields = [enc.encode('omt-terminal-auth-v2-offer'), this._authV2Profile(profile, 1),
            this._authField(session), this._authField(device), ecdh, this._authField(raw)];
        if (profile.authorization === 1) {
            if (!password?.proof?.length || !password.issuedAt) throw new Error('missing password proof');
            const issuedAt = new Uint8Array(8);
            new DataView(issuedAt.buffer).setBigUint64(0, BigInt(password.issuedAt), false);
            fields.push(this._authField(password.proof), Uint8Array.of(password.registerKey ? 1 : 0), issuedAt);
        }
        return this._authBytes(...fields);
    }

    _canonicalAuthV2Response(pending, body) {
        const profile = body.identityHandshake;
        const bytes = this._authV2Profile(profile, 2);
        const offer = pending.v2.profile;
        const ecdh = this._u8(body.ecdhPub);
        const raw = this._u8(body.pubkeyRaw);
        const token = this._u8(body.reconnectToken);
        const confirm = this._u8(body.keyConfirm);
        const bootstrap = this._u8(body.bootstrapFingerprint);
        if (profile.deviceId !== offer.deviceId || profile.browserSignature !== offer.browserSignature
            || profile.authorization !== offer.authorization
            || (offer.deviceSignature !== 0 && offer.deviceSignature !== profile.deviceSignature)
            || raw.length !== (profile.deviceSignature === 1 ? 32 : 97)
            || (pending.v2.passwordDeviceKey && !this._constantTimeEqual(pending.v2.passwordDeviceKey, raw))
            || [ecdh, token, confirm].some((value) => value.length !== 32) || ![0, 32].includes(bootstrap.length)) {
            throw new Error('invalid terminal identity response');
        }
        return this._authBytes(new TextEncoder().encode('omt-terminal-auth-v2-response'), bytes,
            this._authField(pending.v2.message), ecdh, this._authField(raw), token, confirm, this._authField(bootstrap));
    }

    // Compute the SSH-style SHA256 fingerprint of a raw 32-byte Ed25519
    // public key: "SHA256:" + base64-nopad(SHA-256(ssh_wire_bytes)).
    //
    // ssh_wire_bytes := u32_be(11) ‖ "ssh-ed25519" ‖ u32_be(32) ‖ raw(32)
    //
    // Matches the format `ssh-keygen -l -f id_ed25519.pub` emits and the
    // fingerprints omtc ships in AUTH_REPLY.pubkey — so we can verify the
    // `pubkey_raw ↔ pubkey` binding without trusting omts.
    async _ed25519SshFingerprint(rawPubkey) {
        const raw = this._u8(rawPubkey);
        if (raw.length !== 32) throw new RangeError('Ed25519 pubkey must be 32 bytes');
        const wire = new Uint8Array(4 + 11 + 4 + 32);
        wire[0] = 0; wire[1] = 0; wire[2] = 0; wire[3] = 11;
        wire.set(new TextEncoder().encode('ssh-ed25519'), 4);
        wire[15] = 0; wire[16] = 0; wire[17] = 0; wire[18] = 32;
        wire.set(raw, 19);
        const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', wire));
        const bin = Array.from(digest, (b) => String.fromCharCode(b)).join('');
        return `SHA256:${btoa(bin).replace(/=+$/, '')}`;
    }

    // Byte-exact mirror of Rust `canonical_auth_reply_message` in
    // crates/omt-common/src/proto.rs. Layout:
    //   DOMAIN "omt-v3-auth-reply-v1" (20B)
    //   u16_be sid_len ‖ sid (UTF-8)
    //   browser_ecdh (32B) ‖ omtc_ecdh (32B)
    //   u16_be token_len ‖ reconnect_token
    // Cross-stack test vector in web/src/js/__tests__/e2e_auth_reply_signature.test.js
    // pins these bytes to the Rust-side committed vector.
    _canonicalAuthReplyMessage(sid, browserEcdh, omtcEcdh, reconnectToken) {
        const DOMAIN = new TextEncoder().encode('omt-v3-auth-reply-v1'); // 20 bytes
        const sidBytes = new TextEncoder().encode(sid);
        if (sidBytes.length > 0xFFFF) throw new RangeError('sid too long');
        const token = this._u8(reconnectToken);
        if (token.length > 0xFFFF) throw new RangeError('reconnect_token too long');
        const browser = this._u8(browserEcdh);
        const omtc = this._u8(omtcEcdh);
        const out = new Uint8Array(DOMAIN.length + 2 + sidBytes.length + 32 + 32 + 2 + token.length);
        let o = 0;
        out.set(DOMAIN, o); o += DOMAIN.length;
        out[o++] = (sidBytes.length >> 8) & 0xFF;
        out[o++] = sidBytes.length & 0xFF;
        out.set(sidBytes, o); o += sidBytes.length;
        out.set(browser, o); o += 32;
        out.set(omtc, o); o += 32;
        out[o++] = (token.length >> 8) & 0xFF;
        out[o++] = token.length & 0xFF;
        out.set(token, o);
        return out;
    }

    // Verify omtc's ECDH identity-binding signature on an AUTH_REPLY.
    // Returns 'ok' | 'rotated' | 'reject'. Does NOT persist anything — the
    // caller decides when to TOFU-pin and when a rotated key runs the
    // known_hosts ceremony.
    //
    // Why this closes the omts-impersonation hole: key_confirm proves the
    // peer did the ECDH, but a compromised omts did the ECDH. Only a peer
    // holding omtc's identity private key can produce a valid Ed25519
    // signature over the canonical message — so matching signature →
    // genuine omtc. Closes issue #53.
    //
    // 'rotated': the signature IS valid under the presented key, but the key
    // differs from the pinned bytes for this device. That is how a device
    // whose identity legitimately changed (reinstall, deliberate re-key)
    // presents itself — rejecting it outright used to dead-end such devices
    // behind a permanent impersonation warning. The caller routes 'rotated'
    // into the known_hosts rotation ceremony (§6.8), which re-anchors the new
    // key to the device's bootstrap fingerprint; anything invalid still
    // rejects hard.
    async _verifyAuthReplySignature({
        sid, browserEcdh, omtcEcdh, ecdhSignature,
        pubkeyRaw, fingerprint, reconnectToken, deviceId,
    }) {
        const hosts = this._knownHostsLoad();
        const known = hosts[deviceId];

        // Strict mode (#54): empty signature is never acceptable. The one-shot
        // legacy branch was removed after CLIENT >= 3.30.0 rollout.
        if (!ecdhSignature || ecdhSignature.length === 0) return 'reject';
        if (ecdhSignature.length !== 64) return 'reject';
        if (!pubkeyRaw || pubkeyRaw.length !== 32) return 'reject';

        // fp ↔ raw binding: reject if the received fingerprint doesn't match
        // the SSH SHA256 of the received raw pubkey. Prevents omts from
        // swapping raw bytes while keeping the advertised fingerprint.
        let computedFp;
        try {
            computedFp = await this._ed25519SshFingerprint(pubkeyRaw);
        } catch { return 'reject'; }
        if (computedFp !== fingerprint) return 'reject';

        const msg = this._canonicalAuthReplyMessage(
            sid, browserEcdh, omtcEcdh, reconnectToken,
        );
        if (!(await this._e2eVerifyIdentitySignature('ed25519', pubkeyRaw, msg, ecdhSignature))) {
            return 'reject';
        }

        // Pinned match: if we've stored a raw pubkey for this device before,
        // this reply's raw pubkey MUST equal the pinned bytes. A mismatch
        // after a VALID signature is not impersonation — the signature
        // already proves the peer controls the presented key — it is a key
        // change, resolved by the caller through the gated rotation ceremony.
        // An unparsable pin is store poisoning (issue #128): fail closed.
        if (known && known.pubkey_raw_b64) {
            let pinned;
            try { pinned = this._u8(this._b64decode(known.pubkey_raw_b64)); }
            catch { return 'reject'; }
            if (pinned.length !== 32) return 'reject';
            if (!this._constantTimeEqual(pinned, this._u8(pubkeyRaw))) {
                return 'rotated';
            }
        }

        return 'ok';
    }

    // The caller supplies the algorithm required by the protocol or identity
    // pin. A key or signature never selects its own verifier.
    async _e2eVerifyIdentitySignature(algorithm, publicKey, message, signature) {
        const keyBytes = this._u8(publicKey);
        const signatureBytes = this._u8(signature);
        try {
            if (algorithm === 'ed25519' && keyBytes.length === 32 && signatureBytes.length === 64) {
                const ed = await this._e2eGetEd25519();
                return ed ? await ed.verify(signatureBytes, message, keyBytes) : false;
            }
            if (algorithm === 'ecdsa-p384-sha384'
                && keyBytes.length === 97 && keyBytes[0] === 0x04 && signatureBytes.length === 96) {
                const key = await crypto.subtle.importKey(
                    'raw', keyBytes, { name: 'ECDSA', namedCurve: 'P-384' }, false, ['verify'],
                );
                return await crypto.subtle.verify(
                    { name: 'ECDSA', hash: 'SHA-384' }, key, signatureBytes, message,
                );
            }
        } catch {
            return false;
        }
        return false;
    }

    // Build deterministic 12-byte nonce: sender_id[4 BE] || seq[8 BE].
    _e2eBuildNonce(senderId, seq) {
        const nonce = new Uint8Array(12);
        const v = new DataView(nonce.buffer);
        v.setUint32(0, senderId, false);
        // seq can exceed 32 bits; split into hi/lo
        const n = Number(seq);
        v.setUint32(4, (n / 0x100000000) >>> 0, false);
        v.setUint32(8, n >>> 0, false);
        return nonce;
    }

    // sender_id is this browser's nonce prefix (see _e2eBuildNonce); omtc is
    // always 0. It is derived here and never read back from the AUTH reply:
    // AuthBody.sender_id is plaintext and outside the Ed25519-signed
    // canonical message, so a malicious relay could zero it and make this
    // browser reuse omtc's nonces under the shared session key (issue #16
    // W6-01). The transport key is unique per handshake, so observers get
    // unrelated ids and the relay has no say.
    // Label is a stability contract — it decides the nonce prefix of every
    // frame this browser sends — never change it. 0 is never returned: a
    // zero prefix is retried with '#n' (n = 1..8) appended to the label.
    async _e2eDeriveSenderId(rawKeyBytes, attempt = 0) {
        const key = await crypto.subtle.importKey(
            'raw', rawKeyBytes, { name: 'HMAC', hash: 'SHA-256' }, false, ['sign']
        );
        const label = attempt ? 'omt-v3-sender-id-v1#' + attempt : 'omt-v3-sender-id-v1';
        const mac = new Uint8Array(await crypto.subtle.sign('HMAC', key, new TextEncoder().encode(label)));
        const id = ((mac[0] << 24) >>> 0) + (mac[1] << 16) + (mac[2] << 8) + mac[3];
        if (id !== 0) return id;
        return attempt < 8 ? this._e2eDeriveSenderId(rawKeyBytes, attempt + 1) : 1;
    }

    // Encrypt body for outgoing frame.
    // Returns Uint8Array: nonce(12) || ciphertext || tag(16).
    // First byte of plaintext is comp algorithm (0=NONE, 1=LZ4).
    async _e2eEncrypt(session, headerBytes, body) {
        // Compress before encryption — comp byte is first byte of encrypted body
        let payload;
        if (body.length > 256) {
            const compressed = LZ4.compress(body);
            if (compressed.length < body.length * 0.9) {
                payload = new Uint8Array(1 + compressed.length);
                payload[0] = 1; // COMP_LZ4
                payload.set(compressed, 1);
            } else {
                payload = new Uint8Array(1 + body.length);
                payload[0] = 0; // COMP_NONE
                payload.set(body, 1);
            }
        } else {
            payload = new Uint8Array(1 + body.length);
            payload[0] = 0; // COMP_NONE
            payload.set(body, 1);
        }

        const nonce = this._e2eBuildNonce(session.senderId, session.sendSeq);
        session.sendSeq++;
        const ct = await crypto.subtle.encrypt(
            { name: 'AES-GCM', iv: nonce, additionalData: headerBytes },
            session.currentKey, payload
        );
        const sealed = new Uint8Array(12 + ct.byteLength);
        sealed.set(nonce);
        sealed.set(new Uint8Array(ct), 12);
        return sealed;
    }

    // Decrypt incoming frame body.
    // Input: nonce(12) || ciphertext || tag(16). Returns plaintext Uint8Array.
    // First byte of decrypted payload is comp algorithm (0=NONE, 1=LZ4).
    async _e2eDecrypt(session, headerBytes, sealed) {
        if (sealed.length < 28) throw new Error('sealed too short: ' + sealed.length);
        const nonce = sealed.slice(0, 12);
        const ctWithTag = sealed.slice(12);
        const payload = new Uint8Array(await crypto.subtle.decrypt(
            { name: 'AES-GCM', iv: nonce, additionalData: headerBytes }, session.currentKey, ctWithTag,
        ));
        // Decompress: first byte is comp algorithm
        if (payload.length === 0) return payload;
        const comp = payload[0];
        const data = payload.subarray(1);
        if (comp === 0) return data; // COMP_NONE
        if (comp === 1) return LZ4.decompress(data); // COMP_LZ4
        throw new Error('unsupported compression: ' + comp);
    }

    _e2eClearPendingRekey(entry) {
        const pending = entry?.e2ePendingRekey;
        if (pending?.timeoutTimer) clearTimeout(pending.timeoutTimer);
        if (entry) entry.e2ePendingRekey = null;
    }

    _e2eOwnsAuthAttempt(sessionId, ws, attempt) {
        const entry = this.terminals?.[sessionId];
        return !!entry && entry.ws === ws && entry.e2eAuthAttempt === attempt;
    }

    _e2eOwnsPendingAuth(sessionId, ws, pending) {
        return !!pending
            && pending.ws === ws
            && this.__e2ePending?.[sessionId] === pending
            && this._e2eOwnsAuthAttempt(sessionId, ws, pending.attempt);
    }

    _e2eAuthReplyEchoRequired(sessionId, isRejection = false) {
        const rawVersion = this.sessions?.find?.((session) => session.id === sessionId)?.client_version;
        const parts = String(rawVersion || '').split('.').map((part) => Number.parseInt(part, 10));
        if (parts.length !== 3 || parts.some((part) => !Number.isInteger(part) || part < 0)) {
            return false;
        }
        const [major, minor, patch] = parts;
        const [requiredMajor, requiredMinor, requiredPatch] = isRejection
            ? [3, 39, 36]
            : [3, 15, 0];
        return major > requiredMajor
            || (major === requiredMajor && minor > requiredMinor)
            || (major === requiredMajor && minor === requiredMinor && patch >= requiredPatch);
    }

    _e2eClearPendingAuth(sessionId, entry = null, ws = null) {
        const pending = this.__e2ePending?.[sessionId];
        if (!ws || pending?.ws === ws) {
            if (this.__e2ePending) delete this.__e2ePending[sessionId];
        }
        const authAttempt = entry?.e2eAuthAttempt;
        if (entry && (!ws || authAttempt?.ws === ws)) entry.e2eAuthAttempt = null;
        // Issue #3: a torn-down handshake must also end the trust ceremony it
        // opened. Before this, a timed-out attempt left its modal pending —
        // the verdict could never install (isValid fails) yet the modal kept
        // blocking the decision queue, so every later session queued behind
        // a dead ceremony. Match by ceremony owner (never by deviceId alone:
        // a sibling session may be mid-ceremony for the same device) and
        // settle as reject — the AUTH handler's ownership check right after
        // the await drops the stale verdict silently instead of rejecting a
        // newer attempt. Covers WS close AND same-WS attempt replacement:
        // _e2eStartAuth re-runs this when it takes over a session.
        const ceremony = this._e2eActiveTofuCeremony;
        if (ceremony?.owner && ceremony.owner.sessionId === sessionId
            && (!ws || ceremony.owner.ws === ws)) {
            try { if (ceremony.invalidate) ceremony.invalidate(); } catch (e) {
                console.warn('E2E: failed to invalidate ceremony on pending-auth cleanup:', e);
            }
        }
        if (this.__pendingSessionKeys?.[sessionId]) {
            if (!ws) {
                delete this.__pendingSessionKeys[sessionId];
            } else {
                const remaining = this.__pendingSessionKeys[sessionId]
                    .filter((frame) => frame.ws !== ws);
                if (remaining.length > 0) this.__pendingSessionKeys[sessionId] = remaining;
                else delete this.__pendingSessionKeys[sessionId];
            }
        }
    }

    _e2eDropIncompleteSessionForWs(sessionId, ws) {
        const session = this.__e2eSessions?.[sessionId];
        if (!session || session.ownerWs !== ws || session.currentKey != null) return false;
        delete this.__e2eSessions[sessionId];
        return true;
    }

    _e2eOwnsSessionWs(sessionId, session, ws) {
        const entry = this.terminals?.[sessionId];
        return !!ws
            && entry?.ws === ws
            && session?.ownerWs === ws
            && this._e2e?.[sessionId] === session;
    }

    _e2eBindStallRecovery(sessionId, ws, arm = false) {
        this.stallDetector.disarm(sessionId);
        this.stallDetector.onStall(sessionId, () => this._stallRecoverWs(sessionId, ws));
        if (arm) this.stallDetector.arm(sessionId);
    }

    // Clean up E2E session state.
    _e2eCleanup(sessionId) {
        const entry = this.terminals?.[sessionId];
        this._e2eClearPendingRekey(entry);
        this._e2eClearPendingAuth(sessionId, entry);
        if (typeof document !== 'undefined') {
            const host = (this._splitPane?.(sessionId) || this._splitView?.panes.get(sessionId))?.terminal || document.body;
            host?.querySelectorAll('[data-e2e-authorize-pubkey-modal]').forEach(overlay => {
                if (overlay.dataset.sessionDialogId === sessionId) overlay.remove();
            });
        }
        // §5.6 teardown invariant: the P2P channel's keys are the E2E keys —
        // once the session's E2E state dies the channel ciphertext is
        // undecryptable, so tear it here rather than relying on each caller
        // (reject / rekey fallback / detach / re-auth pre-clean) to remember.
        // p2p.close() tombstones the session; the next grant query reopens it
        // (codex review 2026-09-08: _detachSession nulls ws.onclose before
        // close(), so the _handleTerminalWsClosed hook never fires on the
        // active-detach path and the channel survived with stale ack watermarks).
        if (this._p2p) this._p2p.close(sessionId);
        // Relay-first settle state belongs to the dead E2E epoch as well;
        // the re-auth query must start a fresh clock (and drop any grant
        // parked for the old one).
        this._resetP2pGrantGate?.(sessionId, entry);
        if (this.__e2eSessions) {
            delete this.__e2eSessions[sessionId];
        }
        // Disarm stall detector for this session — no banner to hide since
        // the UI was removed in 3.21.1 (recovery is silent via ws-recycle).
        this.stallDetector.disarm(sessionId);
    }

    // Shared module translator: app `t` first, then central English fallback
    // (see omtModuleT in i18n.js). Kept as a method so fragment tests can stub it.
    _e2eT(key, vars = {}) {
        const mod = globalThis.__omtI18n;
        return mod ? mod.omtModuleT(this, key, vars) : key;
    }

    _e2eLocalizeRejectMessage(errorMsg) {
        const msg = String(errorMsg || '');
        if (msg === 'E2E: generate identity key in Settings') {
            return this._e2eT('e2e_identity_missing_short');
        }
        if (msg === 'E2E: crypto library unavailable') {
            return this._e2eT('e2e_crypto_unavailable');
        }
        if (msg === 'E2E: invalid peer ECDH key') {
            return this._e2eT('e2e_invalid_peer_key');
        }
        if (msg === 'E2E key confirmation failed — possible MITM attack') {
            return this._e2eT('e2e_key_confirm_failed');
        }
        if (msg === 'E2E: key confirmation missing — cannot verify session key') {
            return this._e2eT('e2e_key_confirm_missing');
        }
        if (msg === 'E2E: omtc identity-binding signature invalid — possible impersonation') {
            return this._e2eT('e2e_identity_binding_invalid');
        }
        if (msg === 'E2E: device identity rejected') {
            return this._e2eT('e2e_device_identity_rejected');
        }
        return errorMsg;
    }

    // Reject E2E auth for a session — cleanup, mark rejected, show overlay.
    // opts.mode (default 'e2e-failed'): overlay data-mode —
    //   'e2e-failed' | 'e2e-failed-security' | 'identity-missing'.
    // The Retry button's visibility is driven purely by the overlay's
    // data-mode CSS selectors — security modes hide it, retryable modes show it.
    _e2eReject(sessionId, errorMsg, opts = {}) {
        const { mode = 'e2e-failed', details = null, copyKey = 'overlay_e2e_failed' } = opts;
        errorMsg = this._e2eLocalizeRejectMessage(errorMsg);
        this._resetSessionLoading?.(sessionId);
        this._e2eCleanup(sessionId);
        const entry = this.terminals[sessionId];
        if (entry?.deviceRequestReject) {
            const err = new Error(errorMsg);
            if (details) err.e2eRejectDetails = { ...details, sessionId };
            entry.deviceRequestReject(err);
            return;
        }
        if (entry) {
            clearTimeout(entry.e2eAuthTimer);
            clearTimeout(entry.wsConfirmTimer);
            entry.wsConfirmTimer = null;
            // Drop the reconnect-attempt bookkeeping: a rejected session stops
            // retrying (rejectedBeforeReset), and the 15s attempt timer firing
            // later would re-arm the connDot pulse on top of the security
            // overlay via _abortReconnectAttempt's setConnected(false).
            this._clearReconnectAttemptTimers?.(entry);
            entry.e2eStatus = 'rejected';
            entry.e2eReady = false;
            entry.e2eRejectMsg = errorMsg;
            entry.e2eRejectMode = mode;
            entry.e2eRejectCopyKey = copyKey;
            entry.e2eRejectDetails = details;
            this._e2eUpdateIcon(sessionId);
            if (this.currentSessionId === sessionId || (this._splitPane?.(sessionId) || this._splitView?.panes.has(sessionId))) {
                this._showE2eFailureOverlay(sessionId);
                if (details?.kind === 'authorized_keys_missing' || details?.kind === 'password_rejected') {
                    this._showE2eAuthorizePubkeyModal(sessionId);
                }
            }
        }
    }

    _e2eClearRejection(sessionId, entry) {
        const mode = entry.e2eRejectMode;
        delete entry.e2eRejectMsg;
        delete entry.e2eRejectMode;
        delete entry.e2eRejectCopyKey;
        delete entry.e2eRejectDetails;
        if (!mode) return;
        const overlay = this._splitView
            ? this._splitPane?.(sessionId)?.reconnectOverlay
            : this.currentSessionId === sessionId && document.getElementById('disconnectedOverlay');
        if (overlay?.dataset.mode === mode) this.closeOverlay(sessionId);
    }

    // ── Rename Intent (#66) ─────────────────────────────────────

    /**
     * Build a signed RenameIntentBody for a (scope, scope_id, new_value)
     * tuple. Returned as a base64-encoded protobuf-serialized blob ready
     * to attach to the HTTP rename body as `intent_b64`. Throws if the
     * browser identity key or protobuf helper is unavailable; callers fall
     * back to legacy unsigned rename in that case (omtc accepts during grace
     * window with `deprecated_unsigned: true` in the ack).
     *
     * @param {"device"|"session"} scope
     * @param {string} scopeId
     * @param {string} newValue user-typed string (may have leading/trailing
     *   whitespace; canonicalized inside canonicalIntentMessage)
     * @param {number|bigint} priorRev current rev from omts; intent will be
     *   signed against this and omtc signs the SignedMetaEntry at priorRev+1
     * @returns {Promise<string>} base64 RenameIntentBody bytes
     */
    async _buildSignedRenameIntent(scope, scopeId, newValue, priorRev) {
        const ri = (typeof window !== 'undefined' && window.__omtRenameIntent) || null;
        if (!ri || typeof ri.canonicalIntentMessage !== 'function' || typeof ri.freshNonce !== 'function') {
            throw new Error('rename-intent: rename_intent module unavailable');
        }
        // B2-a: rename signs under the device's CURRENT effective key —
        // captured once here and reused for the signature. Session renames
        // resolve their device from the session list; device renames are
        // their own scopeId.
        const session = scope === 'session' && this.sessions?.find(item => item.id === scopeId);
        const renameDeviceId = scope === 'device' ? String(scopeId ?? '') : String(session?.device_id || '');
        const wireScopeId = session?.wire_id || scopeId;
        const action = { key: 'unlock_identity_action_rename' };
        const captured = session?.profile_id
            ? await this._captureWorkspaceDeviceIdentity(session.profile_id, session.wire_device_id, action)
            : await this._captureDeviceIdentity(renameDeviceId, action);
        let identityPubkeySsh;
        let identityKeyRef = null;
        if (captured) {
            identityPubkeySsh = captured.pubkeySsh;
            identityKeyRef = captured.keyRef;
        } else {
            identityPubkeySsh = await this._getIdentityPublicKeySSH({
                key: 'unlock_identity_action_rename',
            });
        }
        if (!identityPubkeySsh) {
            throw new Error('rename-intent: identity public key unavailable');
        }
        const identity = this._connectionPublicKey(identityPubkeySsh);
        const identityPubkeyRaw = identity.algorithm === 1 ? identity.raw : this._authBytes(Uint8Array.of(identity.algorithm), identity.raw);

        const nonce = ri.freshNonce();
        const issuedAtSecs = Math.floor(Date.now() / 1000);
        const issuedAt = BigInt(issuedAtSecs);
        const priorRevBig = BigInt(priorRev);
        const priorRevWire = Number(priorRevBig);
        if (!Number.isSafeInteger(priorRevWire) || priorRevWire < 0) {
            throw new Error('rename-intent: prior_rev is outside JS protobuf safe integer range');
        }
        const args = {
            scope,
            scope_id: wireScopeId,
            field: 'name',
            new_value: newValue,
            prior_rev: priorRevBig,
            nonce,
            issued_at: issuedAt,
        };
        const signature = await this._signWithIdentity(
            ri.canonicalIntentMessage(args), identityKeyRef);

        // Contract §1.2 (r2 R2-4): native cannot un-sign — an intent whose
        // binding moved between capture and sign completion must never be
        // submitted. Callers surface the typed error; no unsigned fallback.
        if (captured && !(await this._identitySnapshotCurrent(captured))) {
            throw this._identityUnlockError('binding_changed',
                this.t('identity_error_binding_changed'));
        }

        const P = this._Proto;
        // qwen Q12: send the user-typed value as-is. omtc canonicalizes
        // before re-computing the signed bytes (NFC + trim) so the signature
        // verifies regardless of whether the user typed leading/trailing
        // whitespace; the SignedMetaEntry omtc emits attests the canonical
        // bytes (matching what canonicalIntentMessage signed).
        const intent = P.RenameIntentBody.create({
            scope,
            scopeId: wireScopeId,
            field: 'name',
            newValue,
            priorRev: priorRevWire,
            nonce,
            issuedAt: issuedAtSecs,
            userPubkey: identityPubkeyRaw,
            signature,
        });
        const bytes = P.RenameIntentBody.encode(intent).finish();
        return this._b64encode(bytes);
    }

    /** Convenience getter for callers (devices/sessions UI) — returns true
     * iff the browser has the rename-intent module and an identity source that
     * can sign. When false, the rename UI skips the intent envelope and relies
     * on the legacy unsigned path. */
    isRenameIntentReady() {
        return !!(
            window.__omtRenameIntent
            && (this._nativeIdentityBridge || this._isTauri || this.cryptoReady || this._identity)
        );
    }

    /** base64-encode a Uint8Array (or any byte array) for HTTP transport. */
    _b64encode(bytes) {
        let s = '';
        for (let i = 0; i < bytes.length; i++) s += String.fromCharCode(bytes[i]);
        return btoa(s);
    }

    // issue #3 / archive#31: user-wait hook shared by the auth-start
    // identity capture and the AUTH-reply trust decision — every interval
    // spent waiting for a human (unlock prompt/queue, TOFU queue/ceremony)
    // suspends the connect budget and surfaces a loading step.
    _e2eUserWaitPause(sessionId) {
        if (typeof this._pauseUserWaitBudgets !== 'function') return null;
        return (kind) => {
            const stop = this._pauseUserWaitBudgets(sessionId, kind);
            this._appendSessionLoadingStep?.(sessionId, this._e2eT(
                kind === 'trust-queue' ? 'loading_wait_trust_queue'
                    : kind === 'trust-input' ? 'loading_wait_trust_input'
                        : 'loading_wait_identity_unlock'));
            return stop;
        };
    }

    // ── Auth Flow ──────────────────────────────────────────────

    // Start E2E auth handshake for a session.
    // Generates X25519 ephemeral, signs (challenge || ecdh_pub || sid) with Ed25519 identity,
    // sends TYPE_AUTH frame.
    async _e2eStartAuth(sessionId, ws) {
        const entry = this.terminals?.[sessionId];
        if (!entry || entry.ws !== ws) return false;
        // gitea#9: a pending password-mode retry (stashed by the auth-rejected
        // modal via _e2eRetryAuthWithPassword) flips this handshake to
        // auth_method="password". Cleared on success in _e2eHandleAuthReply —
        // the password never outlives a completed handshake.
        const pwAuth = this.__e2ePasswordAuth?.[sessionId] || null;
        const authMethod = pwAuth ? 'password' : 'ed25519';
        const attempt = { ws };
        // Issue #3: taking the session over on the SAME ws must also retire
        // the previous attempt's pending ceremony (see _e2eClearPendingAuth —
        // the queue would otherwise wait on a verdict that can never install).
        this._e2eClearPendingAuth(sessionId, entry, ws);
        entry.e2eAuthAttempt = attempt;
        this._appendSessionLoadingStep?.(sessionId, 'E2E authentication');
        // B2-a: the device whose key this session will use is fixed AT AUTH
        // START — later session-list refreshes must not re-target it.
        const viewerTarget = entry.deviceViewerTarget;
        const authDeviceId = viewerTarget?.deviceId || String(
            this.sessions?.find((s) => s.id === sessionId)?.device_id || '',
        );
        const wireDeviceId = viewerTarget?.wireDeviceId || entry.wireDeviceId || authDeviceId;
        const identityDeviceId = viewerTarget?.accountEndpointId || wireDeviceId;
        const wireSessionId = entry.wireSessionId || sessionId;
        let captured = null;
        let pubkeySSH = null;
        // archive#31: unlock prompts/queues during identity capture are user
        // waits — suspend the budget for their duration (issue #3 sibling).
        const unlockUserWait = this._e2eUserWaitPause(sessionId);
        try {
            if (this._shellInfo?.multi_profile && (!viewerTarget?.fingerprint || viewerTarget?.fingerprintFromServer) && authDeviceId) {
                await this._inheritWorkspaceTrust(entry.workspaceProfileId, authDeviceId, identityDeviceId, wireDeviceId);
            }
            const action = { key: 'unlock_identity_action_connect', onUserWait: unlockUserWait };
            if (entry.workspaceProfileId && !this._shellInfo?.local_direct_devices) {
                captured = await this._captureWorkspaceDeviceIdentity(entry.workspaceProfileId, identityDeviceId, action);
            } else if (!this._shellInfo?.profile?.direct && !entry.workspaceProfileId) {
                captured = await this._captureDeviceIdentity(viewerTarget?.accountEndpointId || authDeviceId, action);
            }
            if (!captured && entry.workspaceProfileId && this._shellInfo?.local_direct_devices) {
                const keyRef = { global: true };
                const pubkeySsh = await this._getIdentityPublicKeySSH(keyRef, action);
                if (pubkeySsh) captured = { keyRef, pubkeySsh, deviceId: identityDeviceId };
            }
            if (!captured) {
                // Legacy path (browser / old native / mobile): exactly the
                // pre-B2-a behavior, no keyRef anywhere.
                pubkeySSH = await this._getIdentityPublicKeySSH({
                    key: 'unlock_identity_action_connect',
                    onUserWait: unlockUserWait,
                });
            } else {
                pubkeySSH = captured.pubkeySsh;
            }
        } catch (e) {
            // #227: a cancelled unlock or an unreadable key file must not be
            // misreported as "no identity key — generate one in Settings".
            if (!this._e2eOwnsAuthAttempt(sessionId, ws, attempt)) return false;
            if (this._isIdentityUnlockError(e)) {
                console.error('E2E: identity unlock failed:', e.message);
                this._e2eReject(sessionId, e.message, {
                    mode: e.reason === 'cancelled' ? 'identity-cancelled' : 'identity-missing',
                    copyKey: e.reason === 'cancelled' ? 'overlay_identity_cancelled' : 'overlay_identity_missing',
                });
                return false;
            }
            // Unknown native failure — reject the session visibly instead of
            // leaving the fire-and-forget callers an unhandled rejection.
            console.error('E2E: identity key error:', e);
            this._e2eReject(sessionId, String(e?.message || e), {
                mode: 'identity-missing',
                copyKey: 'overlay_identity_missing',
            });
            return false;
        }
        if (!this._e2eOwnsAuthAttempt(sessionId, ws, attempt)) return false;
        if (!this.cryptoReady || !pubkeySSH) {
            console.error('E2E: no identity key — cannot establish encrypted session');
            this._e2eReject(sessionId, 'E2E: generate identity key in Settings', {
                mode: 'identity-missing',
                copyKey: 'overlay_identity_missing',
            });
            return false;
        }

        const x25519 = await this._e2eGetX25519();
        if (!this._e2eOwnsAuthAttempt(sessionId, ws, attempt)) return false;
        if (!x25519) {
            console.error('E2E: X25519 library unavailable — cannot establish encrypted session');
            this._e2eReject(sessionId, 'E2E: crypto library unavailable');
            return false;
        }

        // Generate X25519 ephemeral keypair
        const privKey = x25519.utils.randomPrivateKey();
        const pubKey = x25519.getPublicKey(privKey);

        // #66 phase 4b: include the browser identity's raw Ed25519 pubkey
        // BEFORE signing the auth blob so user_pubkey_raw is covered by
        // AuthBody.signature. This is the same key users deploy to
        // authorized_keys, so rename intent trust matches the SSH trust anchor.
        let userPubkey = null;
        let connectionKey = null;
        try {
            connectionKey = this._connectionPublicKey(pubkeySSH);
            userPubkey = connectionKey.raw;
            this._userKeyPub = userPubkey;
        } catch (e) {
            console.warn('E2E: identity raw pubkey unavailable for #66 rename intent', e);
        }

        // Sign (challenge || ecdh_pub || session_id || user_pubkey_raw)
        // with Ed25519 identity. user_pubkey_raw is empty bytes for old
        // browsers without #66 (back-compat: omtc verifies same empty
        // suffix and the byte string collapses to the legacy 3-field
        // form, so the existing 3-field signature still verifies).
        //
        // gitea#25: on the password path the layout extends to
        // (… || pake_finish || register_key_byte) so a compromised omts
        // can neither transplant the KE3 onto another handshake nor flip
        // register_key false→true. The password itself never crosses the
        // wire — OPAQUE (see _pakeClientStart/_pakeClientFinish).
        const enc = new TextEncoder();
        const pin = this._knownHostsLoad()[authDeviceId];
        const useV2 = !!viewerTarget || connectionKey?.algorithm === 2 || pin?.auth_version === 2 || entry.e2eIdentityV2 === true;
        let v2 = null;
        if (useV2) {
            if (!connectionKey || !authDeviceId) {
                this._e2eReject(sessionId, this._e2eT('e2e_versioned_key_required'));
                return false;
            }
            const profile = {
                version: 2, flight: 1, browserSignature: connectionKey.algorithm,
                deviceSignature: pin?.auth_version === 2 ? pin.signature_algorithm : 0,
                keyExchange: 1, aead: 1, deviceId: wireDeviceId, authorization: pwAuth ? 1 : 0,
            };
            if (pin?.auth_version === 2 && ![1, 2].includes(profile.deviceSignature)) {
                this._e2eReject(sessionId, this._e2eT('e2e_versioned_reply_required'));
                return false;
            }
            v2 = { profile, message: pwAuth ? null : this._canonicalAuthV2Offer(wireSessionId, profile, pubKey, connectionKey.raw) };
        }
        const challengeBytes = enc.encode(authMethod);
        const sidBytes = enc.encode(wireSessionId);
        const userPkBytes = userPubkey || new Uint8Array(0);
        let pakeStart = null;
        let issuedAtSecs = 0;
        let tsBytes = null;
        if (pwAuth) {
            // omtc binds the login to the exact key it will authorize —
            // user_pubkey_raw must be the raw connection key (round-2 P1-1).
            if (!(userPubkey instanceof Uint8Array) || !(userPubkey.length === 32 || v2 && userPubkey.length === 97)) {
                console.error('E2E: raw connection key unavailable for password auth');
                this._e2eReject(sessionId, this._e2eT('e2e_password_pubkey_unavailable'));
                return false;
            }
            issuedAtSecs = Math.floor(Date.now() / 1000);
            tsBytes = new Uint8Array(8);
            new DataView(tsBytes.buffer).setBigUint64(0, BigInt(issuedAtSecs), false);
            // gitea#25 OPAQUE: KE1 only. The wasm module is the browser-side
            // client; a load failure fails CLOSED (no legacy-proof fallback).
            try {
                pakeStart = await this._pakeClientStart(pwAuth.password);
            } catch (e) {
                console.error('E2E: pake client start failed:', e);
                this._e2eReject(sessionId, this._e2eT('e2e_password_module_unavailable'));
                return false;
            }
        }
        const proofBytes = new Uint8Array(0);
        const rkByte = pwAuth ? new Uint8Array([pwAuth.registerKey ? 1 : 0]) : null;
        const signMsg = new Uint8Array(
            challengeBytes.length + pubKey.length + sidBytes.length + userPkBytes.length
            + proofBytes.length + (rkByte ? 1 : 0) + (tsBytes ? 8 : 0)
        );
        let off = 0;
        signMsg.set(challengeBytes, off); off += challengeBytes.length;
        signMsg.set(pubKey, off);         off += pubKey.length;
        signMsg.set(sidBytes, off);       off += sidBytes.length;
        signMsg.set(userPkBytes, off);    off += userPkBytes.length;
        if (proofBytes.length) { signMsg.set(proofBytes, off); off += proofBytes.length; }
        if (rkByte) { signMsg.set(rkByte, off); off += 1; }
        if (tsBytes) signMsg.set(tsBytes, off);
        const signature = v2 && pwAuth ? new Uint8Array(0)
            : await this._signWithIdentity(v2?.message || signMsg, captured?.keyRef || null);
        if (!this._e2eOwnsAuthAttempt(sessionId, ws, attempt)) return false;

        // Contract §1.2: the AUTH becomes invalid when the device's binding
        // moved between capture and send — re-check right before the frame.
        // Ownership FIRST after the await (r2 R2-1): a replacement handshake
        // may have taken over while the registry query ran — the stale
        // verdict must never tear down the NEWER attempt.
        const staleBeforeSend = captured
            && !(await this._identitySnapshotCurrent(captured));
        if (!this._e2eOwnsAuthAttempt(sessionId, ws, attempt)) return false;
        if (staleBeforeSend) {
            this._e2eReject(sessionId, this.t('identity_error_binding_changed'), {
                mode: 'identity-missing',
                copyKey: 'overlay_identity_missing',
            });
            return false;
        }

        // Store pending state for completion in handleAuthReply.
        // `ws` is stored so _e2eHandleAuthReply can drop late replies that
        // belong to a prior handshake on a now-closing socket — otherwise
        // ECDH(newPriv × oldPeerPub) produces a wrong shared secret and the
        // key_confirm mismatch surfaces as a false-positive "possible MITM".
        // `publicKey` is the browser's own ecdh_pub — compared against the
        // device reply's ecdh_pub_echo so that broadcast AUTH replies
        // belonging to *another* observer on the same session are silently
        // dropped before ECDH (race root cause of the 2026-04-22 MITM banner).
        if (!this.__e2ePending) this.__e2ePending = {};
        this.__e2ePending[sessionId] = {
            x25519Private: privKey,
            publicKey: pubKey,
            identityPubkeySsh: pubkeySSH,
            // B2-a: raw form of the same identity, stashed for the
            // per-session identity snapshot written on AUTH reply.
            identityPubkeyRaw: userPubkey ? new Uint8Array(userPubkey) : null,
            // B2-a operation snapshot (§1.3): reconnect checks and the
            // invalidation chain read THESE, not the global cache.
            identityKey: captured?.keyId ?? null,
            identityScope: captured?.scope ?? null,
            identityDeviceId: captured?.deviceId ?? null,
            identityBindingVersion: captured?.bindingVersion ?? null,
            identityKeyRef: captured?.keyRef ?? null,
            // Full capture for the reply-time freshness re-check (r1 F1):
            // native cannot un-sign after a rebind, so the JS commit point
            // verifies the snapshot before installing session state.
            capturedIdentity: captured,
            ws: ws,
            attempt,
            v2,
            // gitea#25: in-flight OPAQUE login (client state + password for
            // the single KE2 round-trip; cleared with the pending entry).
            // `state` is the one-shot KE2 consumption marker ('ready' →
            // 'finishing' → 'awaiting_result').
            pake: pakeStart ? {
                state: 'ready',
                stateBlob: pakeStart.stateBlob,
                password: pakeStart.password,
                registerKey: !!pwAuth.registerKey,
                issuedAtSecs,
                userPkBytes: new Uint8Array(userPkBytes),
            } : null,
        };

        // Send TYPE_AUTH frame
        const P = this._Proto;
        const authBody = P.AuthBody.create(v2 ? {
            identityHandshake: pwAuth ? { ...v2.profile, flight: 4 } : v2.profile,
            pubkeyRaw: connectionKey.raw,
            ecdhPub: pubKey,
            signature,
            ...(pwAuth ? { pakeRequest: pakeStart.ke1, registerKey: !!pwAuth.registerKey, authIssuedAt: issuedAtSecs } : {}),
        } : {
            pubkey: pubkeySSH,
            ecdhPub: pubKey,
            signature: signature,
            challenge: enc.encode(authMethod),
            // Empty bytes ⇒ pre-#66 browser equivalent (omtc keeps registry
            // empty for this session and rename intent path falls through
            // to legacy unsigned + deprecated_unsigned audit flag).
            userPubkeyRaw: userPubkey || new Uint8Array(0),
            // gitea#25: password-mode sends the OPAQUE KE1 (plus the frozen
            // intent fields); the KE3 finalization follows after the
            // pake_continue round. Absent on the normal ed25519 path.
            ...(pwAuth ? {
                pakeRequest: pakeStart.ke1,
                registerKey: !!pwAuth.registerKey,
                authIssuedAt: issuedAtSecs,
            } : {}),
        });
        const body = P.AuthBody.encode(authBody).finish();
        this._sendFrame(ws, {
            sid: sessionId,
            type: P.MsgType.TYPE_AUTH,
        }, body);

        console.log(
            'E2E: auth request sent for session', sessionId,
            userPubkey ? '(with #66 user_pubkey)' : '(without #66 user_pubkey — legacy)',
        );
        return true;
    }

    // Return this browser's own raw 32-byte Ed25519 public key as a Uint8Array.
    // Used to match SessionKeyBody.pubkey_fingerprint for recipient filtering
    // so broadcasts of other observers' TYPE_SESSION_KEY frames are silently
    // skipped instead of treated as a failed rotation (which triggers re-auth).
    _e2eMyPubkeyRaw(session) {
        // B2-a (contract §1.3): prefer the per-session identity snapshot so
        // concurrent sessions established under different keys don't clobber
        // each other's recipient filtering. The global `_userKeyPub` fallback
        // applies ONLY when the session has no snapshot at all (legacy paths)
        // — a session WITH a snapshot must never borrow the global identity
        // or the browser JWK: fall back inside the snapshot (parse its SSH
        // form), otherwise return null. The SESSION_KEY caller turns null
        // into a visible failure (the stall watchdog is not armed before the
        // first SESSION_KEY, so silent drops would hang the session).
        const ident = session?.identity;
        if (!ident) {
            if (this._userKeyPub instanceof Uint8Array && this._userKeyPub.length === 32) {
                return this._userKeyPub;
            }
        } else {
            if (ident.pubkeyRaw instanceof Uint8Array && [32, 97].includes(ident.pubkeyRaw.length)) {
                return ident.pubkeyRaw;
            }
            try {
                const parsed = this._connectionPublicKey(ident.pubkeySsh).raw;
                if (parsed instanceof Uint8Array && [32, 97].includes(parsed.length)) {
                    return parsed;
                }
            } catch (e) {
                // snapshot unusable → drop frames below (never borrow global)
            }
            return null;
        }
        const jwk = this._identity?.privateKeyJwk;
        if (!jwk?.x) return null;
        // base64url → bytes (JWK uses unpadded base64url per RFC 7518)
        let b64 = jwk.x.replace(/-/g, '+').replace(/_/g, '/');
        const pad = b64.length % 4;
        if (pad === 2) b64 += '==';
        else if (pad === 3) b64 += '=';
        try {
            return Uint8Array.from(atob(b64), c => c.charCodeAt(0));
        } catch (e) {
            console.warn('E2E: failed to decode own pubkey:', e);
            return null;
        }
    }

    // Handle TYPE_AUTH reply from client.
    // Completes ECDH, derives TRANSPORT key, verifies key_confirm, checks TOFU.
    // Stashes the transport key in `_e2e[sid].transportKey` — `currentKey` stays
    // null until the subsequent TYPE_SESSION_KEY frame delivers the shared
    // session key, wrapped under this transport key.
    async _e2eHandleAuthReply(sessionId, header, authBody, ws = null) {
        // Get pending state
        const pending = this.__e2ePending?.[sessionId];
        if (!this._e2eOwnsPendingAuth(sessionId, ws, pending)) {
            console.debug('E2E: dropping auth reply without current websocket ownership for session', sessionId);
            return;
        }

        // Observer disambiguation: server ws_relay fans out every AUTH reply
        // on a session to every observer. Require this request's ECDH echo for
        // current omtc versions before accepting either success or rejection.
        const echo = this._u8(authBody.ecdhPubEcho);
        if (echo.length > 0) {
            if (!pending.publicKey || !this._constantTimeEqual(echo, this._u8(pending.publicKey))) {
                console.debug('E2E: dropping broadcast auth reply (ecdh_pub_echo != self) for session', sessionId);
                return;
            }
        } else if (this._e2eAuthReplyEchoRequired(sessionId, header.status === 'unauthorized')) {
            console.debug('E2E: dropping auth reply without required ecdh_pub_echo for session', sessionId);
            return;
        }

        if (header.status === 'identity_handshake_required') {
            const entry = this.terminals?.[sessionId];
            if (!pending.v2 && echo.length === 32 && entry?.ws === ws) {
                entry.e2eIdentityV2 = true;
                await this._e2eStartAuth(sessionId, ws);
            } else {
                this._e2eReject(sessionId, this._e2eT('e2e_versioned_key_required'));
            }
            return;
        }

        // ── gitea#25 OPAQUE middle round ────────────────────────────────
        // The device answered our KE1 with a KE2 (and its identity pubkey,
        // which the PAKE context/identifiers need at finish time). Verify
        // the KE2, build the KE3, sign it with the same password-method
        // layout and send — the NEXT auth reply then takes the normal
        // success/rejection paths below.
        if (header.status === 'pake_continue') {
            if (!pending.pake) {
                console.error('E2E: pake_continue reply without an in-flight PAKE login');
                this._e2eReject(sessionId, 'E2E: unexpected pake_continue');
                return;
            }
            // One-shot: the KE2 round is consumed by the FIRST reply. A
            // replayed/duplicated pake_continue after the KE3 left (or
            // while it is being built) must be dropped, not re-finished —
            // the password is already blanked and a second KE3 would burn
            // nothing but confusion.
            if (pending.pake.state !== 'ready') {
                console.debug('E2E: dropping duplicate pake_continue for session', sessionId);
                return;
            }
            const ke2 = this._u8(authBody.pakeResponse);
            const devicePubkey = this._u8(authBody.pubkeyRaw);
            let deviceSize = 32;
            if (pending.v2) {
                try {
                    const profile = authBody.identityHandshake;
                    this._authV2Profile(profile, 5);
                    const offer = pending.v2.profile;
                    if (profile.deviceId !== offer.deviceId || profile.authorization !== 1
                        || profile.browserSignature !== offer.browserSignature
                        || (offer.deviceSignature !== 0 && offer.deviceSignature !== profile.deviceSignature)) {
                        throw new Error('password reply changed the requested identity profile');
                    }
                    deviceSize = profile.deviceSignature === 2 ? 97 : 32;
                } catch (_) {
                    this._e2eReject(sessionId, this._e2eT('e2e_versioned_reply_required'));
                    return;
                }
            }
            if (!ke2.length || devicePubkey.length !== deviceSize) {
                console.error('E2E: malformed pake_continue reply (missing ke2/device key)');
                this._e2eReject(sessionId, 'E2E: malformed pake_continue reply');
                return;
            }
            // Mark BEFORE the first await so a concurrent reply on the same
            // pending entry sees the login as taken.
            pending.pake.state = 'finishing';
            let ke3 = null;
            try {
                ke3 = await this._pakeClientFinish(
                    pending.pake, ke2, devicePubkey, this.terminals?.[sessionId]?.wireSessionId || sessionId, pending.publicKey);
            } catch (e) {
                // A KE2 that fails client-side verification (wrong key,
                // swapped device identity, context mismatch) IS the
                // wrong-password outcome. Ownership re-check first: if a
                // newer attempt already took over during the await, this
                // stale failure must not tear down the NEW handshake.
                if (!this._e2eOwnsPendingAuth(sessionId, ws, pending)) return;
                console.error('E2E: pake client finish failed:', e);
                // Classify as password_rejected (same details shape as the
                // server-side rejection path) so the RETRY modal with the
                // password section comes up — not the generic failure
                // overlay, which would strand the user a click away from
                // re-entering the password.
                const wrongMsg = this._e2eT('e2e_password_wrong');
                const title = this._e2eT('e2e_password_modal_title');
                this._e2eReject(sessionId, wrongMsg, {
                    details: {
                        kind: 'password_rejected',
                        title,
                        body: wrongMsg,
                        pubkey: pending.identityPubkeySsh || '',
                        message: title + '\n\n' + wrongMsg,
                    },
                });
                return;
            }
            if (!this._e2eOwnsPendingAuth(sessionId, ws, pending)) return;
            // Sign the password-method layout with the KE3 in the proof
            // slot — exactly what omtc's handle_auth_request rebuilds.
            const enc = new TextEncoder();
            const userPk = pending.identityPubkeyRaw instanceof Uint8Array
                ? pending.identityPubkeyRaw : new Uint8Array(0);
            const wireSessionId = this.terminals?.[sessionId]?.wireSessionId || sessionId;
            const sidBytes = enc.encode(wireSessionId);
            const tsBytes = new Uint8Array(8);
            new DataView(tsBytes.buffer).setBigUint64(0, BigInt(pending.pake.issuedAtSecs), false);
            const rkByte = new Uint8Array([pending.pake.registerKey ? 1 : 0]);
            const signMsg = new Uint8Array(
                'password'.length + pending.publicKey.length + sidBytes.length
                + userPk.length + ke3.length + 1 + 8);
            let off = 0;
            signMsg.set(enc.encode('password'), off); off += 'password'.length;
            signMsg.set(pending.publicKey, off); off += pending.publicKey.length;
            signMsg.set(sidBytes, off); off += sidBytes.length;
            signMsg.set(userPk, off); off += userPk.length;
            signMsg.set(ke3, off); off += ke3.length;
            signMsg.set(rkByte, off); off += 1;
            signMsg.set(tsBytes, off);
            if (pending.v2) {
                pending.v2.passwordDeviceKey = devicePubkey.slice();
                pending.v2.message = this._canonicalAuthV2Offer(wireSessionId, pending.v2.profile, pending.publicKey, userPk, {
                    proof: ke3, registerKey: pending.pake.registerKey, issuedAt: pending.pake.issuedAtSecs,
                });
            }
            const signature = await this._signWithIdentity(pending.v2?.message || signMsg, pending.identityKeyRef || null);
            if (!this._e2eOwnsPendingAuth(sessionId, ws, pending)) return;
            const P = this._Proto;
            const body = P.AuthBody.encode(P.AuthBody.create(pending.v2 ? {
                identityHandshake: pending.v2.profile,
                pubkeyRaw: userPk,
                ecdhPub: pending.publicKey,
                signature,
                pakeFinish: ke3,
                registerKey: pending.pake.registerKey,
                authIssuedAt: pending.pake.issuedAtSecs,
            } : {
                pubkey: pending.identityPubkeySsh,
                ecdhPub: pending.publicKey,
                signature,
                challenge: enc.encode('password'),
                userPubkeyRaw: userPk,
                pakeFinish: ke3,
                registerKey: pending.pake.registerKey,
                authIssuedAt: pending.pake.issuedAtSecs,
            })).finish();
            this._sendFrame(ws, { sid: sessionId, type: P.MsgType.TYPE_AUTH }, body);
            // The password is no longer needed; the pending entry keeps the
            // handshake state for the final reply, and the login is marked
            // consumed so a replayed pake_continue cannot re-finish it.
            pending.pake.state = 'awaiting_result';
            pending.pake.password = '';
            return;
        }

        // Check for rejection only after exact request correlation. A rejection
        // is broadcast just like a success reply and must not reject siblings.
        if (header.status === 'unauthorized') {
            const errorMsg = authBody.challenge && authBody.challenge.length > 0
                ? new TextDecoder().decode(authBody.challenge)
                : 'Unauthorized';
            console.error('E2E: auth rejected for session', sessionId, ':', errorMsg);
            const details = this._e2eAuthRejectedDetails(errorMsg, pending.identityPubkeySsh || '');
            this._e2eReject(sessionId, details.message, {
                details,
                copyKey: details.kind === 'authorized_keys_missing'
                    ? 'overlay_e2e_authorize_required'
                    : 'overlay_e2e_failed',
            });
            return;
        }

        const versioned = !!pending.v2;
        let transcript = null;
        if (versioned || authBody.identityHandshake) {
            try {
                if (!versioned || echo.length !== 32 || header.status) throw new Error('unexpected identity reply');
                transcript = this._canonicalAuthV2Response(pending, authBody);
            } catch (error) {
                this._e2eReject(sessionId, this._e2eT('e2e_versioned_reply_required'), {
                    mode: 'e2e-failed-security', copyKey: 'overlay_e2e_security_warning',
                });
                return;
            }
        }

        const x25519 = await this._e2eGetX25519();
        if (!this._e2eOwnsPendingAuth(sessionId, ws, pending)) return;
        if (!x25519) return;

        // ECDH: compute shared secret
        const peerEcdhPub = new Uint8Array(authBody.ecdhPub);
        const sharedSecret = x25519.getSharedSecret(pending.x25519Private, peerEcdhPub);

        // Validate shared secret — reject all-zero (small subgroup attack)
        if (sharedSecret.every(b => b === 0)) {
            console.error('E2E: ECDH shared secret is all-zero — possible small subgroup attack');
            // Retryable: a transient lib/RNG glitch can produce an all-zero secret once. Real small-subgroup attacks still fail on retry.
            this._e2eReject(sessionId, 'E2E: invalid peer ECDH key');
            return;
        }

        // Derive raw key bytes via HKDF (needed for key_confirm verification)
        const wireSessionId = this.terminals?.[sessionId]?.wireSessionId || sessionId;
        const rawKeyBytes = await this._e2eDeriveRawKey(sharedSecret, sessionId, versioned);
        if (!this._e2eOwnsPendingAuth(sessionId, ws, pending)) return;

        // issue #16 W6-01: our sender_id comes from the transport key, never
        // from the reply's (unsigned) AuthBody.sender_id — see
        // _e2eDeriveSenderId. It is derived here, before the TOFU ceremony:
        // the derivation is an await, and an await between the identity
        // binding check and the install reopens the window that check closes
        // (codex r1 — the binding could move while the HMAC ran).
        const senderId = await this._e2eDeriveSenderId(rawKeyBytes);
        if (!this._e2eOwnsPendingAuth(sessionId, ws, pending)) return;

        // Verify key_confirm from client before accepting session key
        if (authBody.keyConfirm && authBody.keyConfirm.length > 0) {
            const expectedConfirm = await this._computeKeyConfirm(rawKeyBytes, versioned);
            if (!this._e2eOwnsPendingAuth(sessionId, ws, pending)) return;
            const receivedConfirm = new Uint8Array(authBody.keyConfirm);
            if (!this._constantTimeEqual(expectedConfirm, receivedConfirm)) {
                console.error('E2E: key_confirm verification FAILED — possible MITM for session', sessionId);
                this._e2eReject(sessionId, 'E2E key confirmation failed — possible MITM attack', {
                    mode: 'e2e-failed-security',
                    copyKey: 'overlay_e2e_security_warning',
                });
                return;
            }
        } else {
            console.error('E2E: missing key_confirm in auth reply — rejecting session', sessionId);
            // Retryable: omtc may have dropped key_confirm due to a transient protocol glitch. Persistent omission still fails on retry.
            this._e2eReject(sessionId, 'E2E: key confirmation missing — cannot verify session key');
            return;
        }

        // Import raw key bytes as AES-GCM CryptoKey (TRANSPORT key — used only
        // to unwrap the shared session_key delivered in a subsequent
        // TYPE_SESSION_KEY frame).
        const transportKey = await this._e2eImportAesKey(rawKeyBytes);
        if (!this._e2eOwnsPendingAuth(sessionId, ws, pending)) return;

        // TOFU: check client fingerprint against known_hosts
        const clientFingerprint = authBody.pubkey;
        const entry = this.terminals[sessionId];
        const session = this.sessions?.find(s => s.id === sessionId);
        const viewerTarget = entry.deviceViewerTarget;
        const deviceName = viewerTarget?.name || session?.device_name || session?.device_id || 'unknown';
        const deviceId = viewerTarget?.deviceId || session?.device_id || sessionId;
        const wireDeviceId = viewerTarget?.wireDeviceId || entry.wireDeviceId || deviceId;

        // Verify omtc's ECDH identity-binding signature before trusting
        // pubkey_raw / fingerprint. A compromised omts can pass key_confirm
        // (it did the ECDH) but cannot produce a valid Ed25519 signature
        // without omtc's identity private key. Closes issue #53.
        // 'rotated' = signature valid but key differs from the pin: a device
        // whose identity changed. It must re-anchor through the gated
        // known_hosts rotation ceremony below — never auto-accepted, never
        // a dead-end reject either.
        const reconnectTokenBytes = this._u8(authBody.reconnectToken);
        const deviceSignature = versioned ? authBody.identityHandshake.deviceSignature : 1;
        let sigOk;
        if (versioned) {
            try {
                const raw = this._u8(authBody.pubkeyRaw);
                const pin = this._knownHostsLoad()[deviceId];
                sigOk = (wireDeviceId === pending.v2.profile.deviceId
                    && await this._connectionSshFingerprint(deviceSignature, raw) === clientFingerprint
                    && await this._e2eVerifyIdentitySignature(deviceSignature === 1 ? 'ed25519' : 'ecdsa-p384-sha384', raw, transcript, authBody.ecdhSignature))
                    ? (pin?.pubkey_raw_b64 && pin.pubkey_raw_b64 !== this._b64encode(raw) ? 'rotated' : 'ok')
                    : 'reject';
            } catch (_) { sigOk = 'reject'; }
        } else {
            sigOk = await this._verifyAuthReplySignature({
            sid: wireSessionId,
            browserEcdh: pending.publicKey,
            omtcEcdh: peerEcdhPub,
            ecdhSignature: this._u8(authBody.ecdhSignature),
            pubkeyRaw: this._u8(authBody.pubkeyRaw),
            fingerprint: clientFingerprint,
            reconnectToken: reconnectTokenBytes,
            deviceId,
            });
        }
        if (!this._e2eOwnsPendingAuth(sessionId, ws, pending)) return;
        if (viewerTarget?.fingerprint && (!versioned || clientFingerprint !== viewerTarget.fingerprint)) {
            this._e2eReject(sessionId, this._e2eT('e2e_device_identity_rejected'), {
                mode: 'e2e-failed-security',
            });
            return;
        }
        if (sigOk === 'reject') {
            console.error('E2E: ecdh_signature verification FAILED — possible omts impersonation, session', sessionId);
            this._e2eReject(sessionId, 'E2E: omtc identity-binding signature invalid — possible impersonation', {
                mode: 'e2e-failed-security',
                copyKey: 'overlay_e2e_security_warning',
            });
            return;
        }
        if (sigOk === 'rotated') {
            console.warn('E2E: device', deviceId, 'presented a new identity key with a valid signature — entering rotation ceremony');
        }
        if (versioned) {
            if (pending.confirmingV2) return;
            pending.confirmingV2 = true;
        }
        // `pubkeyRaw` is now cryptographically bound to this handshake —
        // Task 5 persists it into known_hosts.
        const verifiedPubkeyRawB64 = btoa(
            String.fromCharCode(...this._u8(authBody.pubkeyRaw)),
        );
        const bootstrapFingerprint = this._u8(authBody.bootstrapFingerprint);
        // Latest-wins proof snapshot: a TOFU modal opened on an earlier round
        // captures that round's (possibly empty, pre-`init --bootstrap-only`)
        // proof. When the device later starts sending one, the still-open
        // modal must verify against the newest signed reply, not its stale
        // snapshot — otherwise the user is stuck on "upgrade omtc" forever.
        this._e2eLatestAuthProof = {
            deviceId,
            verifiedPubkeyRawB64,
            bootstrapFingerprint,
        };
        // S1 binding: a proof for the same device under a different identity
        // key invalidates an open trust ceremony — its verify/pin/continue
        // object is the old key, and letting it decide would trust a key the
        // user never verified. The incumbent pinned key is exempt: it keeps
        // proving liveness while its successor's rotation ceremony is open.
        this._e2eSupersedeOpenCeremonyIfStale(deviceId, clientFingerprint, verifiedPubkeyRawB64);
        // isValid rides along so the decision can verify, at dequeue / modal
        // open / pin-write time, that THIS auth attempt still owns the session
        // (issue #210 S1 — a replaced pending must not get a pin written).
        // #239 R2: capture which trust path authorized this handshake (see
        // _e2eCreateTargetBinding) — 'first_seen'/'changed' ceremonies are
        // user-visible; 'match' is a silent fast path against an old pin.
        // Issue #3 / archive#31: the queue wait and the ceremony input are
        // USER waits — they must not spend the connect budget (the 15s
        // watchdog tearing a pending ceremony is the first-connect loop).
        const tofuDecision = {};
        const userWaitPause = this._e2eUserWaitPause(sessionId);
        // Only a local user-supplied direct fingerprint (never an omts catalog
        // fingerprint) may bypass the first-seen TOFU ceremony — and NEVER when
        // an existing local known_hosts pin disagrees (`sigOk === 'rotated'`).
        const existingPin = this._knownHostsLoad()[deviceId];
        const hasConflictingPin = Boolean(
            existingPin?.pubkey_raw_b64 && existingPin.pubkey_raw_b64 !== verifiedPubkeyRawB64,
        );
        const allowDirectUserPinFastPath = Boolean(
            viewerTarget?.fingerprint
            && !viewerTarget.fingerprintFromServer
            && !hasConflictingPin
            && sigOk !== 'rotated',
        );
        const tofuOk = allowDirectUserPinFastPath ? true : await this._knownHostsCheck(
            deviceId, clientFingerprint, deviceName, undefined, undefined,
            verifiedPubkeyRawB64, bootstrapFingerprint,
            {
                isValid: () => this._e2eOwnsPendingAuth(sessionId, ws, pending),
                decisionOut: tofuDecision,
                onUserWait: userWaitPause,
                owner: { sessionId, ws, attempt: pending.attempt },
                authVersion: versioned ? 2 : 1,
                signatureAlgorithm: deviceSignature,
                passive: Boolean(this.terminals?.[sessionId]?.passiveTofu),
            },
        );
        const tofuFresh = tofuDecision.action === 'first_seen' || tofuDecision.action === 'changed';
        if (!this._e2eOwnsPendingAuth(sessionId, ws, pending)) return;
        // Contract §1.2: the binding may have moved while the user sat in
        // the TOFU ceremony — a stale snapshot must not install session
        // state (r1 F1). Ownership first after the await (r2 R2-1): the
        // stale verdict must never reject a NEWER pending.
        if (tofuOk === 'superseded') {
            // This reply's ceremony was invalidated because the device went on
            // to present a different identity key (issue #210 S1). The
            // replacement handshake owns the session and shares this pending —
            // exit WITHOUT _e2eReject: a rejection would tear down the pending
            // the replacement still needs (verified reply B must survive the
            // superseded reply A).
            console.debug('E2E: auth reply for session', sessionId,
                'superseded by a different identity key — dropping silently');
            return;
        }

        if (tofuOk === 'passive_deferred') {
            this._e2eReject(sessionId, 'E2E: device trust deferred until user action', {
                mode: 'e2e-failed',
                details: { kind: 'tofu_deferred' },
            });
            return;
        }

        if (!tofuOk || tofuOk === 'cooldown_suppressed') {
            const suppressed = tofuOk === 'cooldown_suppressed';
            console.error('E2E: user rejected TOFU for session', sessionId);
            if (!suppressed) {
                const rejectedDeviceId = this.terminals?.[sessionId]?.deviceViewerTarget?.deviceId
                    || this.sessions?.find(s => s.id === sessionId)?.device_id;
                if (rejectedDeviceId) {
                    this._markDeviceTofuRejected?.(rejectedDeviceId, 60000);
                }
            }
            this._e2eReject(sessionId, 'E2E: device identity rejected', {
                mode: 'e2e-failed',
                copyKey: 'overlay_tofu_rejected',
                details: suppressed
                    ? { kind: 'tofu_rejected', cooldownSuppressed: true }
                    : { kind: 'tofu_rejected' },
            });
            return;
        }

        let confirmation = null;
        if (versioned) {
            const message = this._authBytes(new TextEncoder().encode('omt-terminal-auth-v2-confirm'), transcript);
            try {
                confirmation = await this._signWithIdentity(message, pending.identityKeyRef);
            } catch (error) {
                if (this._e2eOwnsPendingAuth(sessionId, ws, pending)) {
                    this._e2eReject(sessionId, this._e2eT('overlay_identity_missing'));
                }
                return;
            }
        }
        const staleAfterTofu = !!(pending.capturedIdentity
            && !(await this._identitySnapshotCurrent(pending.capturedIdentity)));
        if (!this._e2eOwnsPendingAuth(sessionId, ws, pending)) return;
        if (staleAfterTofu) {
            this._e2eReject(sessionId, this.t('identity_error_binding_changed'), {
                mode: 'identity-missing', copyKey: 'overlay_identity_missing',
            });
            return;
        }

        // Stash transport key — currentKey stays null until TYPE_SESSION_KEY
        // arrives and is unwrapped. e2eReady / stall detector / TYPE_CREATE
        // all fire from _e2eHandleSessionKey (initial-delivery branch), not
        // here — that preserves the invariant that currentKey is the shared
        // session_key across observers, not this browser's transport key.
        // senderId was derived above (issue #16 W6-01). Nothing awaits from
        // the binding check on: the state installed below is the state that
        // check saw.
        this._e2e[sessionId] = {
            sessionId,
            senderId,
            transportKey,
            currentKey: null,
            currentKv: 0,
            sendSeq: 0,
            ownerWs: ws,
            reconnectToken: authBody.reconnectToken ? new Uint8Array(authBody.reconnectToken) : null,
            authVersion: versioned ? 2 : 1,
            browserSignature: pending.v2?.profile.browserSignature || 1,
            deviceSignature,
            verifiedDeviceFingerprint: clientFingerprint,
            // Raw 32-byte Ed25519 verifying key from the AUTH reply (field 10).
            // The browser derives the identity trust code directly from this
            // value. Legacy `authBody.pubkey` is only a SHA-256 fingerprint.
            pubkeyRaw: authBody.pubkeyRaw && [32, 97].includes(authBody.pubkeyRaw.length)
                ? new Uint8Array(authBody.pubkeyRaw) : null,
            // #239 R2: true iff this handshake's trust decision was a fresh
            // user-visible ceremony (see the AUTH handler above).
            tofuFresh,
            // B2-a: per-session identity snapshot captured at AUTH time.
            // SESSION_KEY recipient filtering and resume checks read this
            // instead of the global `_userKeyPub`; keyId/versions activate
            // with the multi-key registry (contract connection-keys-b2a §1.3).
            identity: (pending?.identityPubkeyRaw || pending?.identityPubkeySsh) ? {
                // B2-a registry context (contract §1.3): reconnect checks and
                // the invalidation chain read these; null until a registry is
                // present (legacy single-key paths stay exactly as before).
                keyId: pending?.identityKey ?? null,
                scope: pending?.identityScope ?? null,
                deviceId: pending?.identityDeviceId ?? null,
                bindingVersion: pending?.identityBindingVersion ?? null,
                keyRef: pending?.identityKeyRef ?? null,
                // r4 R4-3: the account generation rides with the snapshot —
                // SESSION_KEY/REKEY checks must die across logout/re-login.
                accountGen: pending?.capturedIdentity?.accountGen ?? null,
                pubkeyRaw: pending.identityPubkeyRaw || null,
                pubkeySsh: pending.identityPubkeySsh || null,
                identityVersion: 0,
            } : null,
            _sendQueue: Promise.resolve(),
        };
        // gitea#8 snapshot V2 identity fingerprints, warmed at handshake
        // install: viewer_id = SHA-256(our authenticated Ed25519 pubkey),
        // source_id = SHA-256(the verified device/omtc pubkey). Async by
        // necessity (Web Crypto); snapshot requests read the cached bytes
        // and fall back to legacy until they exist (X3 keeps legacy alive).
        {
            const sess = this._e2e[sessionId];
            const warm = async () => {
                try {
                    const viewer = sess?.identity?.pubkeyRaw;
                    if (viewer instanceof Uint8Array && [32, 97].includes(viewer.length)) {
                        sess.viewerIdV2 = new Uint8Array(await crypto.subtle.digest('SHA-256', viewer));
                    }
                    const source = sess?.pubkeyRaw;
                    if (source instanceof Uint8Array && [32, 97].includes(source.length)) {
                        sess.sourceIdV2 = new Uint8Array(await crypto.subtle.digest('SHA-256', source));
                    }
                } catch (e) { /* stays legacy until a later handshake warms it */ }
            };
            warm();
        }

        // Clear only the attempt that installed this transport key.
        if (this.__e2ePending?.[sessionId] === pending) delete this.__e2ePending[sessionId];
        const currentEntry = this.terminals?.[sessionId];
        if (currentEntry?.e2eAuthAttempt === pending.attempt) {
            currentEntry.e2eAuthAttempt = null;
        }

        if (versioned) {
            const P = this._Proto;
            const proof = P.AuthBody.encode(P.AuthBody.create({
                identityHandshake: { ...authBody.identityHandshake, flight: 3 },
                ecdhPubEcho: pending.publicKey,
                signature: confirmation,
            })).finish();
            this._sendFrame(ws, { sid: sessionId, type: P.MsgType.TYPE_AUTH }, proof);
        }

        // The reply's value is logged for diagnosis only (a relay-rewritten
        // one shows up here); it is not used.
        console.log('E2E: transport key derived for', sessionId,
            'sender_id=' + senderId + ' (omtc offered ' + authBody.senderId + ')',
            '— waiting for TYPE_SESSION_KEY');

        // Drain any TYPE_SESSION_KEY frames that arrived before us. Race is
        // legal on reordering-prone transports; see _e2eHandleSessionKey.
        const queuedSessionKeys = this.__pendingSessionKeys?.[sessionId];
        if (queuedSessionKeys && queuedSessionKeys.length > 0) {
            console.log('E2E: draining', queuedSessionKeys.length,
                'pending session key frame(s) for', sessionId);
            delete this.__pendingSessionKeys[sessionId];
            for (const frame of queuedSessionKeys) {
                try {
                    await this._e2eHandleSessionKey(sessionId, frame.header, frame.body, frame.ws);
                } catch (e) {
                    console.warn('E2E: drained session-key frame failed:', e);
                }
            }
        }

        // gitea#9: the handshake completed — drop any password that served
        // this auth so it never outlives a successful handshake. Future
        // connects use the standard ed25519 path (register_key may have
        // appended this browser's key; either way the stash is stale).
        if (this.__e2ePasswordAuth) delete this.__e2ePasswordAuth[sessionId];
    }

    _e2eAuthRejectedMessage(errorMsg, identityPubkeySsh) {
        const pubkeyUnavailable = this._e2eT('e2e_auth_rejected_pubkey_unavailable');
        const pubkey = identityPubkeySsh || pubkeyUnavailable;
        const fallbackReason = this._e2eT('error_unauthorized');
        const header = this._e2eT('e2e_auth_rejected_title', { message: errorMsg || fallbackReason });
        const lower = String(errorMsg || '').toLowerCase();
        if (lower.includes('browser signature verification failed')) {
            const mismatch = this._e2eT('e2e_auth_rejected_signature_mismatch');
            const currentPubkeyLabel = this._e2eT('e2e_current_pubkey_label');
            return header
                + '\n\n' + mismatch
                + '\n\n' + currentPubkeyLabel
                + '\n' + pubkey;
        }
        if (lower.includes('authorized_keys') || lower.includes('authorized keys')) {
            const authorizedKeys = this._e2eT('e2e_auth_rejected_authorized_keys');
            return header
                + '\n\n' + authorizedKeys
                + '\n' + pubkey;
        }
        return header;
    }

    _e2eAuthRejectedDetails(errorMsg, identityPubkeySsh) {
        const message = this._e2eAuthRejectedMessage(errorMsg, identityPubkeySsh);
        const reason = String(errorMsg || '').toLowerCase();
        const pubkey = String(identityPubkeySsh || '').trim();
        const isSignatureMismatch = reason.includes('browser signature verification failed');
        const isAuthorizedKeysMiss = reason.includes('authorized_keys') || reason.includes('authorized keys');
        // gitea#9: the device password path has its own rejection modes —
        // offer the password retry modal instead of the authorized_keys QR
        // ceremony. Matches omtc AuthError strings (PasswordRejected /
        // PasswordDisabled / PasswordStale / RateLimited / PasswordStore).
        if (/password (verification failed|auth is|attempt rejected|request expired)|passwd store/.test(reason)) {
            const title = this._e2eT('e2e_password_modal_title');
            return {
                kind: 'password_rejected',
                title,
                body: String(errorMsg || ''),
                pubkey,
                message: title + '\n\n' + String(errorMsg || ''),
            };
        }
        if (!isSignatureMismatch && isAuthorizedKeysMiss && /^(?:ssh-ed25519|ecdsa-sha2-nistp384)\s+\S+/.test(pubkey)) {
            return {
                kind: 'authorized_keys_missing',
                title: this._e2eT('e2e_authorize_modal_title'),
                body: this._e2eT('e2e_authorize_modal_body'),
                pubkey,
                message,
            };
        }
        return { message };
    }

    _e2eAuthorizePubkeyQrHtml(pubkey) {
        try {
            const helper = globalThis.__omtAuthorizePubkey;
            const svg = helper?.renderAuthorizePubkeyQrSvg?.(pubkey, { cellSize: 5, margin: 1 });
            if (typeof svg === 'string' && svg.trim()) return svg;
        } catch (e) {
            console.warn('E2E: failed to render authorize-pubkey QR:', e);
        }
        return `<div class="e2e-authorize-pubkey-qr-fallback">${this.escHtml(this._e2eT('e2e_authorize_modal_qr_unavailable'))}</div>`;
    }

    _openE2eIdentitySettings() {
        const settingsView = document.getElementById('settingsView');
        const mainArea = document.getElementById('mainArea');
        const helpView = document.getElementById('helpView');
        if (settingsView && mainArea && settingsView.style.display === 'none') {
            mainArea.style.display = 'none';
            if (helpView) helpView.style.display = 'none';
            settingsView.style.display = 'flex';
            this._settingsActive = true;
            this._helpActive = false;
            this._emitCdpEvent?.('navigation', { view: 'settings' });
            this._updateSoftKeyboardVisibility?.();
        } else if (!settingsView && typeof this.toggleSettings === 'function') {
            this.toggleSettings();
        }
        this.settingsTab?.('identity');
    }

    _placeSessionDialog(overlay, host) {
        const inPane = host !== document.body;
        overlay.classList.toggle('split-session-dialog', inPane);
        const dialog = overlay.querySelector('[role="dialog"]');
        if (inPane) dialog?.removeAttribute('aria-modal');
        else dialog?.setAttribute('aria-modal', 'true');
        host.appendChild(overlay);
    }

    _showE2eAuthorizePubkeyModal(sessionId, overrideDetails = null, onRetry = null) {
        if (typeof document === 'undefined') return;
        const details = overrideDetails || this.terminals?.[sessionId]?.e2eRejectDetails;
        const effectiveSessionId = sessionId || details?.sessionId || '';
        if (details?.kind === 'password_rejected') {
            this._showE2ePasswordAuthModal(effectiveSessionId, details, onRetry);
            return;
        }
        if (details?.kind !== 'authorized_keys_missing' || !details.pubkey) return;

        const isSyntheticSid = typeof effectiveSessionId === 'string' && effectiveSessionId.startsWith('@device/');
        const host = (!overrideDetails && !isSyntheticSid && this._splitView)
            ? (this._splitPane?.(effectiveSessionId) || this._splitView.panes.get(effectiveSessionId))?.terminal || document.body
            : document.body;
        if (!host) return;
        host.querySelectorAll('[data-e2e-authorize-pubkey-modal]').forEach(el => el.remove());

        const overlay = document.createElement('div');
        overlay.className = 'modal-overlay';
        overlay.setAttribute('data-e2e-authorize-pubkey-modal', '');
        overlay.dataset.sessionDialogId = effectiveSessionId;
        overlay.style.display = 'flex';

        const qrHtml = this._e2eAuthorizePubkeyQrHtml(details.pubkey);
        const authCtx = details.actionContext || this._pendingTrustContext || null;
        const authCtxHtml = authCtx && authCtx.actionLabel
            ? `<div class="tofu-action-context" data-tofu-action-context="true">`
                + `<div><strong>${this.escHtml(this._e2eT('tofu_ctx_action_label'))}</strong> ${this.escHtml(authCtx.actionLabel)}</div>`
                + `<div><strong>${this.escHtml(this._e2eT('tofu_ctx_why_label'))}</strong> ${this.escHtml(authCtx.reason || this._e2eT('tofu_ctx_why_pubkey'))}</div>`
                + `<div><strong>${this.escHtml(this._e2eT('tofu_ctx_scope_label'))}</strong> ${this.escHtml(authCtx.scopeSummary || this._e2eT('tofu_ctx_scope_default'))}</div>`
                + `</div>`
            : '';
        overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="modal-content e2e-authorize-pubkey-modal e2e-key-dialog" role="dialog" aria-label="${this.escAttr(details.title)}">
                <div class="e2e-key-scroll">
                    <h3>${this.escHtml(details.title)}</h3>
                    ${authCtxHtml}
                    <div class="e2e-options" data-auth-tabs>
                        <button type="button" data-auth-key aria-pressed="true">${this.escHtml(this._e2eT('e2e_auth_key_tab'))}</button>
                        <button type="button" data-auth-password aria-pressed="false">${this.escHtml(this._e2eT('e2e_auth_password_tab'))}</button>
                    </div>
                    <div data-auth-key-panel>
                    <p class="e2e-authorize-pubkey-body">${this.escHtml(details.body)}</p>
                    <div class="e2e-authorize-pubkey-grid">
                        <div class="e2e-key-col">
                            <div class="e2e-key-header">
                                <span>${this.escHtml(this._e2eT('e2e_authorize_modal_pubkey_label'))}</span>
                                <button type="button" class="setup-copy-btn" data-e2e-authorize-copy>${this.escHtml(this._e2eT('copy'))}</button>
                            </div>
                            <div class="e2e-authorize-pubkey-box"><div class="e2e-key-preview">
                                <span data-e2e-authorize-pubkey-text>${this.escHtml(details.pubkey)}</span>
                                <button type="button" data-e2e-key-toggle aria-expanded="false" hidden>${this.escHtml(this._e2eT('install_cmd_expand'))}</button>
                            </div></div>
                        </div>
                        <div class="e2e-authorize-pubkey-qr-col" data-e2e-authorize-pubkey-qr>
                            <div class="e2e-key-header">${this.escHtml(this._e2eT('e2e_authorize_modal_qr_label'))}</div>
                            <div class="e2e-authorize-pubkey-qr-box">${qrHtml}</div>
                        </div>
                    </div>
                    <div class="e2e-authorize-pubkey-qr-hint">${this.escHtml(this._e2eT('e2e_authorize_modal_qr_hint'))}</div>
                    </div>
                    ${this._e2ePasswordSectionHtml(true)}
                </div>
                <div class="modal-actions e2e-authorize-pubkey-actions">
                    ${this._e2ePasswordActionsHtml(true)}
                    <button type="button" class="modal-btn" data-e2e-authorize-open-identity>${this.escHtml(this._e2eT('e2e_authorize_modal_open_identity'))}</button>
                    <button type="button" class="modal-btn" data-e2e-authorize-close>${this.escHtml(this._e2eT('close'))}</button>
                    <button type="button" class="modal-btn primary" data-e2e-authorize-retry>${this.escHtml(this._e2eT('e2e_authorize_modal_retry'))}</button>
                </div>
            </div>`);

        const close = () => { unregister?.(); overlay.remove(); };
        const unregister = this._registerPopupEscape?.(overlay, close);
        overlay.addEventListener('click', (ev) => {
            if (ev.target === overlay) close();
        });
        overlay.querySelector('[data-e2e-authorize-close]')?.addEventListener('click', close);
        overlay.querySelector('[data-e2e-authorize-open-identity]')?.addEventListener('click', () => {
            close();
            this._openE2eIdentitySettings();
        });
        overlay.querySelector('[data-e2e-authorize-copy]')?.addEventListener('click', async (ev) => {
            const button = ev.currentTarget;
            try {
                if (typeof globalThis.navigator?.clipboard?.writeText !== 'function') {
                    throw new Error('clipboard unavailable');
                }
                await globalThis.navigator.clipboard.writeText(details.pubkey);
                button.textContent = this._e2eT('copied');
                setTimeout(() => { button.textContent = this._e2eT('copy'); }, 1500);
            } catch (_) {
                button.textContent = this._e2eT('copy_failed');
                setTimeout(() => { button.textContent = this._e2eT('copy'); }, 1500);
            }
        });
        this._wireE2ePasswordSection(overlay, effectiveSessionId, onRetry);
        this._placeSessionDialog(overlay, host);

        const keyText = overlay.querySelector('[data-e2e-authorize-pubkey-text]');
        const toggle = overlay.querySelector('[data-e2e-key-toggle]');
        const setExpanded = expanded => {
            keyText.parentElement.classList.toggle('expanded', expanded);
            toggle.setAttribute('aria-expanded', String(expanded));
            toggle.textContent = this._e2eT(expanded ? 'install_cmd_collapse' : 'install_cmd_expand');
        };
        toggle.addEventListener('click', () => setExpanded(toggle.getAttribute('aria-expanded') !== 'true'));
        // Observe the full text, not the clipped preview, including split-pane resizes.
        if (typeof ResizeObserver !== 'undefined') {
            const observer = new ResizeObserver(([entry]) => {
                if (!overlay.isConnected) { observer.disconnect(); return; }
                const line = parseFloat(getComputedStyle(keyText).lineHeight);
                toggle.hidden = entry.contentRect.height <= 3 * line + 0.5;
                if (toggle.hidden) setExpanded(false);
            });
            observer.observe(keyText);
        } else {
            setExpanded(true);
        }
    }

    // ── Password-path connect (gitea#9 `omtc passwd`) ──────────

    // ── OPAQUE PAKE client (gitea#25; replaces the retired HMAC proof) ──
    //
    // The browser-side client is a vendored wasm build of the same
    // opaque-ke version the device uses (web/src/js/vendor/, pinned
    // sha256, regenerated ONLY by the release vendor script). A load
    // failure fails CLOSED: no legacy-proof fallback exists.

    // Keep the pinned WASM source inside the standalone HTML, but execute
    // it only in a worker. A fresh worker per operation also releases its
    // WASM memory (including password material) on success, error or timeout.
    async _pakeWasm() {
        if (!this.__pakeWasmPromise) {
            const source = document.getElementById('omt-pake-source')?.textContent;
            if (!source || typeof Worker === 'undefined') throw new Error('omt:pake-worker-unavailable');
            const run = (method, args) => {
                const task = async () => {
                    const bootstrap = async function () {
                        self.onmessage = async ({ data }) => {
                            try {
                                const wasm = await self.__omtPakeLoad();
                                const result = new Uint8Array(wasm[data.method](...data.args));
                                self.postMessage({ result }, [result.buffer]);
                            } catch (_) {
                                self.postMessage({ error: 'omt:pake-operation-failed' });
                            }
                        };
                    };
                    // Trusted Types: the omt-blob-worker policy issues this
                    // blob URL (it only accepts URLs this module created).
                    const url = (globalThis.__omtTrustedBlobWorkerUrl
                        || ((blob) => URL.createObjectURL(blob)))(
                        new Blob([source, '\n;(', bootstrap.toString(), ')();'], { type: 'text/javascript' }));
                    let worker;
                    try {
                        return await new Promise((resolve, reject) => {
                            worker = new Worker(url);
                            const timer = setTimeout(() => reject(new Error('omt:pake-worker-timeout')), 30000);
                            worker.onmessage = ({ data }) => {
                                clearTimeout(timer);
                                data.error ? reject(new Error(data.error)) : resolve(data.result);
                            };
                            worker.onerror = () => { clearTimeout(timer); reject(new Error('omt:pake-worker-failed')); };
                            try { worker.postMessage({ method, args }); }
                            catch (error) { clearTimeout(timer); reject(error); }
                        });
                    } finally {
                        worker?.terminate();
                        (globalThis.__omtTrustedRevokeBlobWorkerUrl
                            || ((u) => URL.revokeObjectURL(String(u))))(url);
                    }
                };
                // A single active operation bounds Argon2 memory even when
                // several sessions ask for password authentication together.
                const pending = (this.__pakeWorkerQueue || Promise.resolve()).then(task);
                this.__pakeWorkerQueue = pending.then(() => {}, () => {});
                return pending;
            };
            this.__pakeWasmPromise = Promise.resolve({
                client_login_start: (...args) => run('client_login_start', args),
                client_login_finish: (...args) => run('client_login_finish', args),
            });
        }
        return this.__pakeWasmPromise;
    }

    // KE1: start a login. Returns { ke1, stateBlob, password } — the
    // password is held in memory for exactly one KE2 round-trip (pending
    // entry lifetime) and never persisted.
    async _pakeClientStart(password) {
        const wasm = await this._pakeWasm();
        const blob = new Uint8Array(await wasm.client_login_start(password));
        const ke1Len = new DataView(blob.buffer, blob.byteOffset, 4).getUint32(0, false);
        return {
            // ke1 is a VIEW for the wire; stateBlob stays the FULL flattened
            // blob — client_login_finish re-splits it internally, so the
            // opaque handle is one allocation and never re-derived.
            ke1: blob.slice(4, 4 + ke1Len),
            stateBlob: blob,
            password,
        };
    }

    // Transport digest — MUST equal omtc auth.rs pake_transport_digest:
    // SHA-256("omt-pake-transport-v1" || browser_ecdh_pub || sid_utf8).
    async _pakeTransportDigest(ecdhPub, sessionId) {
        const enc = new TextEncoder();
        const domain = enc.encode('omt-pake-transport-v1');
        const sidBytes = enc.encode(sessionId);
        const buf = new Uint8Array(domain.length + ecdhPub.length + sidBytes.length);
        buf.set(domain, 0); buf.set(ecdhPub, domain.length); buf.set(sidBytes, domain.length + ecdhPub.length);
        return new Uint8Array(await crypto.subtle.digest('SHA-256', buf));
    }

    // Context — MUST mirror omtc pake.rs build_context byte-for-byte:
    // CTX_DOMAIN || len-prefixed(suite_tag, device_id, digest, sid,
    // user_pk) || register_key_byte || issued_at_be8.
    _pakeContext(deviceId, digest, sessionId, userPubkeyRaw, registerKey, issuedAtSecs) {
        const enc = new TextEncoder();
        const SUITE_TAG = 'omt-pake-r25519-sha512-3dh-argon2id-v1';
        const parts = [
            enc.encode(SUITE_TAG),
            deviceId,
            digest,
            enc.encode(sessionId),
            userPubkeyRaw,
        ];
        let size = 0;
        for (const part of parts) size += 4 + part.length;
        const out = new Uint8Array('omt-pake-ctx-v1'.length + size + 1 + 8);
        let off = 0;
        out.set(enc.encode('omt-pake-ctx-v1'), off); off += 'omt-pake-ctx-v1'.length;
        const dv = new DataView(out.buffer, out.byteOffset);
        for (const part of parts) {
            dv.setUint32(off, part.length, false); off += 4;
            out.set(part, off); off += part.length;
        }
        out[off] = registerKey ? 1 : 0; off += 1;
        dv.setBigUint64(off, BigInt(issuedAtSecs), false);
        return out;
    }

    // KE3: verify KE2 (device identity pubkey rides on the KE2 frame) and
    // produce the finalization.
    async _pakeClientFinish(pake, ke2, devicePubkeyRaw, sessionId, ecdhPub) {
        const wasm = await this._pakeWasm();
        const digest = await this._pakeTransportDigest(ecdhPub, sessionId);
        const context = this._pakeContext(
            devicePubkeyRaw, digest, sessionId, pake.userPkBytes,
            pake.registerKey, pake.issuedAtSecs);
        return new Uint8Array(await wasm.client_login_finish(
            pake.stateBlob, pake.password, ke2, context, devicePubkeyRaw));
    }

    // Shared password block used by both the authorized_keys modal (as an
    // alternative to the add-key ceremony) and the password-rejected modal
    // (wrong password / rate-limited / disabled). Two submit modes mirror
    // the omtc register_key flag: connect once vs connect & remember.
    _e2ePasswordSectionHtml(hidden = false) {
        return `
            <div class="e2e-password-section" data-e2e-authorize-password-section${hidden ? ' hidden' : ''}>
                <div class="e2e-authorize-pubkey-label">${this.escHtml(this._e2eT('e2e_password_connect_label'))}</div>
                <input type="password" class="e2e-password-input" data-e2e-authorize-password
                       autocomplete="new-password" autocapitalize="off" spellcheck="false"
                       placeholder="${this.escAttr(this._e2eT('e2e_password_connect_placeholder'))}">
                <div class="e2e-password-error" data-e2e-authorize-password-error style="display:none"></div>
            </div>`;
    }

    _e2ePasswordActionsHtml(hidden = false) {
        return `<div class="e2e-options e2e-password-actions"${hidden ? ' hidden' : ''}>
            <button type="button" aria-pressed="true" data-e2e-authorize-password-temp>${this.escHtml(this._e2eT('e2e_password_connect_temp'))}</button>
            <button type="button" aria-pressed="false" data-e2e-authorize-password-register>${this.escHtml(this._e2eT('e2e_password_connect_register'))}</button>
        </div>`;
    }

    _wireE2ePasswordSection(overlay, sessionId, onRetry = null) {
        const keyTab = overlay.querySelector('[data-auth-key]');
        const passwordTab = overlay.querySelector('[data-auth-password]');
        const action = overlay.querySelector('[data-e2e-authorize-retry]');
        const once = overlay.querySelector('[data-e2e-authorize-password-temp]');
        const remember = overlay.querySelector('[data-e2e-authorize-password-register]');
        const close = () => overlay.querySelector('[data-e2e-authorize-close]').click();
        const input = overlay.querySelector('[data-e2e-authorize-password]');
        const errBox = overlay.querySelector('[data-e2e-authorize-password-error]');
        if (!input) return;
        let password = !keyTab;
        let registerKey = false;
        const selectMode = persistent => {
            registerKey = persistent;
            once.setAttribute('aria-pressed', String(!persistent));
            remember.setAttribute('aria-pressed', String(persistent));
        };
        once.addEventListener('click', () => selectMode(false));
        remember.addEventListener('click', () => selectMode(true));
        const selectTab = usePassword => {
            password = usePassword;
            keyTab.setAttribute('aria-pressed', String(!password));
            passwordTab.setAttribute('aria-pressed', String(password));
            overlay.querySelector('[data-auth-key-panel]').hidden = password;
            overlay.querySelector('[data-e2e-authorize-open-identity]').hidden = password;
            overlay.querySelector('[data-e2e-authorize-password-section]').hidden = !password;
            overlay.querySelector('.e2e-password-actions').hidden = !password;
            action.textContent = this._e2eT(password ? 'tauri_connect' : 'e2e_authorize_modal_retry');
            if (password) input.focus();
        };
        keyTab?.addEventListener('click', () => selectTab(false));
        passwordTab?.addEventListener('click', () => selectTab(true));
        const submit = () => {
            if (!password) {
                close();
                if (typeof onRetry === 'function') onRetry();
                else this.retryE2E?.(sessionId);
                return;
            }
            const pw = input.value || '';
            // Unicode code-point count — matches omtc's chars().count().
            if ([...pw].length < 8) {
                if (errBox) {
                    errBox.textContent = this._e2eT('e2e_password_too_short');
                    errBox.style.display = '';
                }
                input.focus();
                return;
            }
            close();
            this._e2eRetryAuthWithPassword(sessionId, pw, registerKey, onRetry);
        };
        action.addEventListener('click', submit);
        input.addEventListener('keydown', (ev) => {
            if (ev.key === 'Enter') {
                ev.preventDefault();
                submit();
            }
        });
    }

    // Dedicated rejection modal for password-path failures (wrong password,
    // rate-limited, password auth not enabled on the device). Password
    // section only — the QR/add-key ceremony is not the relevant remedy here.
    _showE2ePasswordAuthModal(sessionId, details, onRetry = null) {
        if (typeof document === 'undefined') return;
        const isSyntheticSid = typeof sessionId === 'string' && sessionId.startsWith('@device/');
        const host = (!onRetry && !isSyntheticSid && this._splitView)
            ? (this._splitPane?.(sessionId) || this._splitView.panes.get(sessionId))?.terminal || document.body
            : document.body;
        if (!host) return;
        host.querySelectorAll('[data-e2e-authorize-pubkey-modal]').forEach(el => el.remove());

        const overlay = document.createElement('div');
        overlay.className = 'modal-overlay';
        overlay.setAttribute('data-e2e-authorize-pubkey-modal', '');
        overlay.dataset.sessionDialogId = sessionId;
        overlay.style.display = 'flex';

        const title = details.title || this._e2eT('e2e_password_modal_title');
        overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="modal-content e2e-authorize-pubkey-modal e2e-key-dialog" role="dialog" aria-label="${this.escAttr(title)}">
                <div class="e2e-key-scroll">
                <h3>${this.escHtml(title)}</h3>
                <p class="e2e-authorize-pubkey-body">${this.escHtml(details.body || '')}</p>
                ${this._e2ePasswordSectionHtml()}
                </div>
                <div class="modal-actions e2e-authorize-pubkey-actions">
                    ${this._e2ePasswordActionsHtml()}
                    <button type="button" class="modal-btn" data-e2e-authorize-close>${this.escHtml(this._e2eT('close'))}</button>
                    <button type="button" class="modal-btn primary" data-e2e-authorize-retry>${this.escHtml(this._e2eT('tauri_connect'))}</button>
                </div>
            </div>`);

        const close = () => { unregister?.(); overlay.remove(); };
        const unregister = this._registerPopupEscape?.(overlay, close);
        overlay.addEventListener('click', (ev) => {
            if (ev.target === overlay) close();
        });
        overlay.querySelector('[data-e2e-authorize-close]')?.addEventListener('click', close);
        this._wireE2ePasswordSection(overlay, sessionId, onRetry);
        this._placeSessionDialog(overlay, host);
        if (onRetry || !this._splitView || this.currentSessionId === sessionId) {
            overlay.querySelector('[data-e2e-authorize-password]')?.focus();
        }
    }

    // Stash password-mode auth options for this session and re-run the
    // connect flow (retryE2E = detach + attach → _e2eStartAuth picks the
    // stash up). Cleared on successful auth in _e2eHandleAuthReply; the
    // stash is per-session so it cannot leak into a different device.
    _e2eRetryAuthWithPassword(sessionId, password, registerKey, onRetry = null) {
        if (!this.__e2ePasswordAuth) this.__e2ePasswordAuth = {};
        if (sessionId) {
            this.__e2ePasswordAuth[sessionId] = {
                password: String(password),
                registerKey: !!registerKey,
            };
        }
        if (typeof onRetry === 'function') onRetry();
        else this.retryE2E?.(sessionId);
    }

    // Update the E2E lock/unlock icon for a session.
    _e2eUpdateIcon(sessionId) {
        if (this.currentSessionId !== sessionId) return;
        const dot = document.getElementById('connDot');
        if (!dot) return;
        const entry = this.terminals[sessionId];
        if (!entry) return;
        if (entry.e2eStatus === 'encrypted') {
            dot.title = 'Connected (E2E encrypted)';
            dot.classList.add('e2e-encrypted');
            dot.classList.remove('e2e-warning');
        } else if (entry.e2eStatus === 'rejected') {
            dot.title = 'E2E auth failed';
            dot.classList.add('e2e-warning');
            dot.classList.remove('e2e-encrypted');
        } else {
            dot.title = this.connected ? 'Connected' : 'Disconnected';
            dot.classList.remove('e2e-encrypted', 'e2e-warning');
        }
    }

    // ── Known Hosts (TOFU) ─────────────────────────────────────

    // Load known_hosts from localStorage.
    //
    // Legacy entries (written before the verification field existed) are
    // migrated on read via migrateKnownHostsEntry — the migration writes back
    // on the next save, so no explicit upgrade step is needed.
    _knownHostsLoad() {
        try {
            const raw = JSON.parse(localStorage.getItem('omt_known_hosts') || '{}');
            const out = {};
            for (const id of Object.keys(raw || {})) {
                // Drop entries whose key (device_id) doesn't match the server
                // id charset — a malformed key can only come from a poisoned
                // store and must never reach attribute-context rendering
                // (issue #128).
                if (!this._isValidKnownHostsDeviceId(id)) continue;
                const m = this.migrateKnownHostsEntry(raw[id]);
                if (m) out[id] = m;
            }
            return out;
        } catch { return {}; }
    }

    // Save known_hosts to localStorage.
    _knownHostsSave(hosts) {
        localStorage.setItem('omt_known_hosts', JSON.stringify(hosts));
    }

    _storeWorkspaceTrust(hosts = this._knownHostsLoad()) {
        if (!this._shellInfo?.multi_profile || this._shellInfo?.profile?.direct || !this._hostInvoke) return;
        const own = Object.fromEntries(Object.entries(hosts).filter(([id]) => !id.includes('~')));
        this._hostInvoke('profile_workspace_store_trust', { hosts: JSON.stringify(own) }).catch(() => {});
    }

    async _inheritWorkspaceTrust(profileId, deviceId, trustDeviceId, fallbackWireId) {
        if (!this._shellInfo?.multi_profile || !this._hostInvoke) return;
        let args;
        if (profileId) {
            const profile = this._workspaceProfiles?.find(item => item.id === profileId);
            if (profile?.direct_device) return;
            args = { profileId };
        } else {
            if (this._shellInfo?.profile?.direct) return;
            args = {};
        }
        const raw = await this._hostInvoke('profile_workspace_read_trust', args);
        if (!raw) return;
        const known = JSON.parse(raw);
        const key = Object.hasOwn(known, trustDeviceId)
            ? trustDeviceId
            : (fallbackWireId && Object.hasOwn(known, fallbackWireId) ? fallbackWireId : null);
        if (!key) return;
        const fresh = this._knownHostsLoad();
        const pin = this.migrateKnownHostsEntry(known[key]);
        if (pin) fresh[deviceId] = pin;
        else delete fresh[deviceId];
        this._knownHostsSave(fresh);
    }

    async _commitWorkspaceTrust(deviceId, pin) {
        if (!this._shellInfo?.multi_profile || !this._hostInvoke) return;
        const listed = this.devices?.find(item => item.id === deviceId)
            || this.allDevices?.find(item => item.id === deviceId);
        let profileId = listed?.profile_id;
        let wireId = listed?.wire_id || deviceId;
        if (!listed && typeof deviceId === 'string' && deviceId.includes('~')) {
            const sep = deviceId.indexOf('~');
            profileId = deviceId.slice(0, sep);
            wireId = deviceId.slice(sep + 1);
        }
        if (profileId) {
            const profile = this._workspaceProfiles?.find(item => item.id === profileId);
            if (profile?.direct_device) return;
            await this._hostInvoke('profile_workspace_update_trust', {
                profileId, deviceId: wireId, pin,
            });
            return;
        }
        // Own account window (no `profileId~` prefix): commit directly to the
        // window's own profile trust store so other workspace windows inherit it.
        if (this._shellInfo?.profile?.direct) return;
        await this._hostInvoke('profile_workspace_update_trust', {
            deviceId: wireId, pin,
        });
    }

    // known_hosts map keys are omts device ids: 16-char CSPRNG hex in honest
    // deployments. Anything outside [A-Za-z0-9_-]{1,64} can only arrive from a
    // compromised omts (or a hand-edited store) and must never be persisted —
    // it lands in attribute-context rendering on the trusted-devices page
    // (issue #128).
    _isValidKnownHostsDeviceId(id) {
        return typeof id === 'string' && (/^[A-Za-z0-9_-]{1,64}$/.test(id)
            || /^(?:default|p_[a-f0-9]{32}|acct_[a-f0-9]{32}|local_[A-Za-z0-9_-]{16})~[A-Za-z0-9_-]{1,64}$/.test(id)
                && this._workspaceProfiles?.some(profile => id.startsWith(profile.id + '~')));
    }

    // Fire-and-forget audit breadcrumb to the server so admin dashboards can
    // see trust decisions across devices. Local known_hosts is still the
    // source of truth; this call MUST NOT gate the UX — if the server is
    // unreachable / rate-limited / returns an error, we log and move on.
    //
    // `event` ∈ {bootstrap, skipped, rotation, upgrade_to_verified}
    // `fingerprint` is the full `ed25519:<64 hex>` identity key we are
    // committing to trust (for bootstrap / rotation / upgrade) or the pubkey
    // that the browser is about to persist un-verified (for skipped). Server
    // validates the shape and rejects anything else with 400 — the browser
    // just swallows the failure.
    _postTrustEvent(deviceId, event, fingerprint, algorithm = 1) {
        try {
            if (typeof fetch !== 'function') return;
            if (!deviceId || !event || !fingerprint) return;
            if (fingerprint.startsWith('SHA256:')) {
                const hash = this._b64decode(fingerprint.slice(7));
                if (hash.length !== 32) return;
                const prefix = algorithm === 2 ? 'ecdsa-p384-sha384' : 'ed25519';
                fingerprint = `${prefix}:${Array.from(hash, (byte) => byte.toString(16).padStart(2, '0')).join('')}`;
            }
            const device = this.devices?.find(item => item.id === deviceId);
            const profile = this._workspaceProfiles?.find(item => item.id === device?.profile_id);
            if (profile?.direct_device || device?.direct_endpoint || this._shellInfo?.profile?.direct) return;
            if (deviceId.includes('~') && !profile) return;
            const payload = {
                device_id:   device?.wire_id || deviceId,
                event:       event,
                fingerprint: fingerprint,
                client_ts:   new Date().toISOString(),
            };
            if (profile) {
                void this._workspaceServerRequest(profile, 'POST', '/api/v1/devices/self/trust-event', payload)
                    .catch(() => {});
                return;
            }
            const body = JSON.stringify(payload);
            // credentials:'same-origin' so the jwt_token cookie rides along.
            // Use _fetch so the URL prefix is applied (served under /omt/...).
            this._fetch('/api/v1/devices/self/trust-event', {
                method:      'POST',
                headers:     { 'content-type': 'application/json' },
                body,
            }).catch(() => {});
        } catch { /* fail silent — audit is best-effort */ }
    }

    // Whether an AUTH proof (fingerprint + raw pubkey, already cryptographically
    // bound by the signature check) supersedes the currently open trust
    // ceremony: same device, different identity key, and not the incumbent
    // pinned key. Issue #210 S1.
    _e2eProofSupersedesOpenCeremony(deviceId, fingerprint, pubkeyRawB64) {
        const active = this._e2eActiveTofuCeremony;
        if (!active || active.deviceId !== deviceId) return false;
        if (active.verifiedPubkeyRawB64 === pubkeyRawB64) return false;
        const known = this._knownHostsLoad()[deviceId];
        if (known
            && (known.pubkey_raw_b64 === pubkeyRawB64 || known.fingerprint === fingerprint)) {
            return false;
        }
        return true;
    }

    // Terminate the open trust ceremony when a newer signed proof for the
    // same device carries a different identity key. The stale ceremony's
    // verdict must neither pin the old key nor let the old handshake proceed;
    // rejecting it is the safe default and the queued decision for the new
    // key re-runs the ceremony against fresh state. Issue #210 S1.
    _e2eSupersedeOpenCeremonyIfStale(deviceId, fingerprint, pubkeyRawB64) {
        if (!this._e2eProofSupersedesOpenCeremony(deviceId, fingerprint, pubkeyRawB64)) return;
        console.warn('E2E: device', deviceId,
            'presented a different identity key while a trust ceremony was open — invalidating it');
        const active = this._e2eActiveTofuCeremony;
        active.superseded = true;
        try { if (active.invalidate) active.invalidate(); } catch (e) {
            console.warn('E2E: failed to invalidate superseded TOFU ceremony:', e);
        }
    }

    // Check client fingerprint against known_hosts. Returns:
    //   true          → proceed with this handshake
    //   'superseded'  → this reply's ceremony was invalidated by a newer,
    //                   different-key proof for the same device; the caller
    //                   must exit silently (no reject — the shared pending
    //                   belongs to the replacement handshake now)
    //   false         → rejected / ceremony stale (opts.isValid failed)
    //
    // §6.8 rev-2 (P1-C): both branches that would accept a trust decision run
    // through the browser-owned TOFU ceremony:
    //   - first_seen  → 16-hex bootstrap commit (legacy omtc), with the
    //                    128-bit identity code accepted for omtc 3.40
    //   - changed     → 8-digit challenge-response code + IndexedDB rate-limit gate
    // The match branch (fingerprint unchanged) still short-circuits.
    //
    // signedMetaEntry (optional): { device_name, hostname, signed: bool } from the
    //   P1-A signed_meta verify pipeline. When present and `signed`, trusted over the
    //   unsigned deviceName/hostname that the wire may carry.
    // opts.isValid (optional): () => bool — liveness of the auth attempt that
    //   opened this decision (issue #210 S1). Checked at dequeue, before the
    //   modal opens, and before the pin write: a decision whose pending was
    //   replaced meanwhile must not open a dialog or persist a verdict.
    // opts.onUserWait (optional): (kind) => stop — user-wait notification for
    //   budget suspension (issue #3 / archive#31). The QUEUE wait starts here
    //   (waiting behind a live ceremony is waiting for a human) and stops at
    //   dequeue; the decision body below owns the ceremony-input interval.
    // opts.owner (optional): { sessionId, ws, attempt } — lets pending-auth
    //   cleanup terminate a ceremony this attempt opened (issue #3).
    // Serialized entry point — see __tofuDecisionQueue. The decision itself
    // runs in _knownHostsCheckDecision; queuing at the decision level (not
    // the modal level) means a waiter that arrives while a twin ceremony is
    // open re-reads known_hosts after the twin anchored the new key and
    // short-circuits as `match`.
    _knownHostsCheck(
        deviceId,
        fingerprint,
        deviceName,
        hostname,
        signedMetaEntry,
        verifiedPubkeyRawB64 = null,
        bootstrapFingerprint = null,
        opts = null,
    ) {
        // Cheap no-side-effect path — don't queue behind a live ceremony.
        if (!fingerprint) return Promise.resolve(true);
        const stopQueueWait = opts?.onUserWait ? opts.onUserWait('trust-queue') : null;
        const queued = this.__tofuDecisionQueue.then(() => {
            // Dequeued: what follows is machine work (storage reads, match
            // check) and resumes the budget; the modal re-suspends on open.
            stopQueueWait?.();
            return this._knownHostsCheckDecision(
                deviceId, fingerprint, deviceName, hostname, signedMetaEntry,
                verifiedPubkeyRawB64, bootstrapFingerprint, opts,
            );
        });
        // Keep the chain alive whichever way the ceremony settles. The chain
        // link resolves even when a predecessor rejected, so stopQueueWait
        // always runs — no leaked suspension on a failed twin.
        this.__tofuDecisionQueue = queued.then(() => undefined, () => undefined);
        return queued;
    }

    async _knownHostsCheckDecision(
        deviceId,
        fingerprint,
        deviceName,
        hostname,
        signedMetaEntry,
        verifiedPubkeyRawB64 = null,
        bootstrapFingerprint = null,
        opts = null,
    ) {
        if (!fingerprint) return true;
        // Stale queued decision: its auth attempt was replaced while it waited
        // behind another ceremony — exit before opening anything (issue #210 S1).
        if (opts && typeof opts.isValid === 'function' && !opts.isValid()) {
            console.warn('E2E: trust decision for', deviceId, 'stale at dequeue — auth attempt replaced');
            return false;
        }
        // User just rejected trusting this device in a preceding ceremony:
        // do not immediately pop a second modal for a queued sibling handshake,
        // and do not reset the 60s cooldown timer.
        if (this._isDeviceTofuRejected?.(deviceId)) {
            console.warn('E2E: trust decision for', deviceId, 'suppressed during TOFU rejection cooldown');
            return 'cooldown_suppressed';
        }

        // device_id is omts-controlled. A malformed id can only come from a
        // compromised relay; refuse the trust decision rather than persist an
        // attacker-shaped known_hosts key (issue #128).
        if (!this._isValidKnownHostsDeviceId(deviceId)) {
            console.error('E2E: malformed device_id from omts — refusing TOFU', deviceId);
            return false;
        }

        const hosts = this._knownHostsLoad();
        const sessionTrust = this._e2eSessionOnlyTrust?.get(deviceId) || null;
        const known = hosts[deviceId] || sessionTrust;
        const knownFromSessionOnly = !hosts[deviceId] && !!sessionTrust;
        if (known?.auth_version === 2 && opts?.authVersion === 1) return false;
        const writeHandshakePin = (record) => {
            if (opts?.authVersion === 2) {
                record.auth_version = 2;
                record.signature_algorithm = opts.signatureAlgorithm;
            }
        };
        const now = new Date().toISOString();
        const nowSec = Math.floor(Date.now() / 1000);

        // Prefer signed metadata when caller supplies it (P1-A signed_meta pipeline).
        const incoming = {
            fingerprint,
            device_name: (signedMetaEntry && signedMetaEntry.device_name) || deviceName,
            hostname:    (signedMetaEntry && signedMetaEntry.hostname)    || hostname,
            signed:      !!(signedMetaEntry && signedMetaEntry.signed),
        };

        // §6.8 upgrade-to-verified: if trusted-devices queued an upgrade for
        // this device AND the existing entry was merely 'skipped', force the
        // bootstrap TOFU ceremony to run again by pretending we have not
        // seen the pubkey before. The flag is cleared on successful accept
        // (see post-bootstrap block below). No-op on a `changed` decision —
        // rotation ceremony stays its own gated flow.
        let forceBootstrap = false;
        try {
            const pending = JSON.parse(localStorage.getItem('omt_pending_upgrade') || '{}');
            if (pending && pending[deviceId]
                && known && known.verification === 'skipped') {
                forceBootstrap = true;
            }
        } catch { /* malformed json — ignore */ }

        const decision = this.resolveKnownHostsDecision(known, incoming, now);

        // #239 R2: let the AUTH handler know whether this handshake's trust
        // decision was a fresh user-visible ceremony ('first_seen' /
        // 'changed') or a silent 'match' against an existing pin — the
        // create target-binding gate only accepts unpinned-at-approval
        // targets over the former.
        if (opts && typeof opts === 'object' && 'decisionOut' in opts && opts.decisionOut) {
            opts.decisionOut.action = decision.action;
        }

        if (forceBootstrap && decision.action === 'match') {
            decision.action = 'first_seen';
            decision.oldEntry = known;
        }

        if (decision.action === 'match') {
            if (knownFromSessionOnly) {
                const updated = { ...decision.entry, pubkey_raw_b64: verifiedPubkeyRawB64 ?? sessionTrust.pubkey_raw_b64 ?? null };
                writeHandshakePin(updated);
                (this._e2eSessionOnlyTrust ||= new Map()).set(deviceId, updated);
                return true;
            }
            hosts[deviceId] = decision.entry;
            hosts[deviceId].pubkey_raw_b64 =
                verifiedPubkeyRawB64 ?? hosts[deviceId].pubkey_raw_b64 ?? null;
            writeHandshakePin(hosts[deviceId]);
            this._knownHostsSave(hosts);
            return true;
        }

        // Background catalog polls must never pop a storm of TOFU dialogs on login.
        // Mark the device as pending trust so the user can approve it on demand.
        if (opts?.passive) {
            (this._untrustedCatalogDeviceIds ||= new Set()).add(deviceId);
            return 'passive_deferred';
        }

        const tofu = (typeof window !== 'undefined' && window.__omtTofu) || null;
        const td   = (typeof window !== 'undefined' && window.__omtTrustedDevices) || null;

        // If the P1-C bundle hasn't loaded yet, we fail CLOSED (spec §6.8 — never
        // silently fall back to an unauthenticated accept path).
        if (!tofu || !td) {
            console.error('E2E: __omtTofu / __omtTrustedDevices missing — cannot verify trust');
            return false;
        }

        const ephemeral = await td.probeEphemeralStorage();

        if (decision.action === 'first_seen') {
            // Spec §9 (item #4): capture the active session id BEFORE the modal
            // opens so a session created while the user is typing the commit does
            // not hijack auto-reattach.
            const sidAtPromptOpen = this.currentSessionId;
            // Bootstrap — the persisted 16-hex commit is the primary path.
            // Keep the 3.40 identity-code verifier as a compatibility path so
            // an omta-only rollout can connect to both omtc generations.
            const model = tofu.buildTofuPromptModel({
                deviceName: incoming.device_name,
                hostname:   incoming.hostname || '',
                oldFp:      null,
                newFp:      fingerprint,
                firstSeen:  null,
                bootstrap:  true,
            });
            // _showTofuModal now resolves one of:
            //   true      — user completed SHA-256 commit verify
            //   'skipped' — user chose the opt-in escape hatch (checkbox + button)
            //   false     — rejected / closed (or superseded, issue #210 S1)
            const ceremony = {
                deviceId, verifiedPubkeyRawB64, invalidate: null, superseded: false,
                // issue #3: pending-auth cleanup matches the ceremony to the
                // attempt that opened it, so a torn-down handshake also ends
                // its modal instead of wedging the queue behind it.
                owner: opts?.owner || null,
            };
            const ceremonyIsValid = () => !(opts && typeof opts.isValid === 'function') || !!opts.isValid();
            this._e2eActiveTofuCeremony = ceremony;
            let result;
            let trustScope = 'persistent';
            const pendingCtx = this._pendingTrustContext && this._pendingTrustContext.deviceId === deviceId
                ? this._pendingTrustContext
                : null;
            try {
                if (!ceremonyIsValid()) {
                    console.warn('E2E: trust decision for', deviceId, 'stale before modal — auth attempt replaced');
                    return false;
                }
                result = await this._showTofuModal(model, {
                    sessionId: opts?.owner?.sessionId,
                    gate: { ok: true, reason: 'bootstrap' },
                    ephemeral,
                    actionContext: pendingCtx,
                    onTrustScopeSelected: (scope) => {
                        trustScope = scope === 'once' ? 'once' : 'persistent';
                    },
                    onOpened: (handle) => { ceremony.invalidate = handle.invalidate; },
                    userWait: opts?.onUserWait || null,
                    onSubmitBootstrapCommit: async (commitHex) => {
                        // Stale-snapshot guard + S1 binding: this modal may
                        // predate a later AUTH that started carrying the proof
                        // (device ran `omtc init --bootstrap-only` after pairing
                        // began). Prefer the newest signed proof for this device
                        // — but only when it belongs to the SAME identity key
                        // this ceremony was opened on. A proof from a different
                        // key is a different handshake object: verifying it here
                        // would pin this ceremony's key on the strength of the
                        // other key's proof (issue #210 S1). Fall back to the
                        // captured pair as a whole — never mix generations.
                        const latest = this._e2eLatestAuthProof;
                        const proof = (latest && latest.deviceId === deviceId
                            && latest.verifiedPubkeyRawB64 === verifiedPubkeyRawB64
                            && latest.bootstrapFingerprint.length)
                            ? latest
                            : { verifiedPubkeyRawB64, bootstrapFingerprint };
                        return await this._verifyBootstrapCommit(
                            deviceId, proof.verifiedPubkeyRawB64, commitHex, proof.bootstrapFingerprint,
                        );
                    },
                    onSubmitBootstrapTrustCode: async (trustCode) => {
                        // The identity code derives from the ceremony's own key
                        // — never substitute a snapshot from another key.
                        return await this._verifyBootstrapTrustCode(
                            verifiedPubkeyRawB64, trustCode,
                        );
                    },
                    onSubmitSkipVerification: async () => true,
                });
            } finally {
                if (this._e2eActiveTofuCeremony === ceremony) {
                    this._e2eActiveTofuCeremony = null;
                }
            }
            if (result === true || result === 'skipped') {
                // The verdict was made for one specific handshake — persist it
                // only while that attempt still owns the session (issue #210
                // S1). A replaced pending re-runs its own decision.
                if (!ceremonyIsValid()) {
                    console.warn('E2E: trust verdict for', deviceId, 'discarded — auth attempt replaced');
                    return false;
                }
                await td.recordAcceptance(deviceId, fingerprint, nowSec);
                // Clear any pending-upgrade flag on a successful bootstrap accept.
                try {
                    const pendingUpgrade = JSON.parse(localStorage.getItem('omt_pending_upgrade') || '{}');
                    if (pendingUpgrade && pendingUpgrade[deviceId]) {
                        delete pendingUpgrade[deviceId];
                        localStorage.setItem('omt_pending_upgrade', JSON.stringify(pendingUpgrade));
                    }
                } catch { /* ignore */ }
                // Re-check at the write itself: recordAcceptance yielded, and
                // the hosts snapshot from decision start may be stale against
                // a twin tab's concurrent write — re-read fresh here.
                if (!ceremonyIsValid()) {
                    console.warn('E2E: trust verdict for', deviceId, 'discarded before pin write — auth attempt replaced');
                    return false;
                }
                if (trustScope === 'once') {
                    // One-time trust: keep the accepted entry in memory for
                    // this window only without persisting to known_hosts.
                    const entry = result === 'skipped'
                        ? this.applySkipVerification(decision.entry)
                        : this.applyBootstrapVerification(decision.entry, now, 'bootstrap');
                    entry.pubkey_raw_b64 = verifiedPubkeyRawB64 ?? entry.pubkey_raw_b64 ?? null;
                    entry.trust_scope = 'once';
                    writeHandshakePin(entry);
                    (this._e2eSessionOnlyTrust ||= new Map()).set(deviceId, entry);
                    this._postTrustEvent(
                        deviceId,
                        result === 'skipped' ? 'skipped_once' : 'bootstrap_once',
                        fingerprint,
                        opts?.signatureAlgorithm,
                    );
                    if (sidAtPromptOpen
                            && sidAtPromptOpen === this.currentSessionId
                            && typeof this.connectTerminal === 'function') {
                        try { this.connectTerminal(sidAtPromptOpen); } catch { /* best-effort UX */ }
                    }
                    return true;
                }
                const freshHosts = this._knownHostsLoad();
                if (freshHosts[deviceId]?.auth_version === 2 && opts?.authVersion === 1) return false;
                freshHosts[deviceId] = result === 'skipped'
                    ? this.applySkipVerification(decision.entry)
                    : this.applyBootstrapVerification(decision.entry, now, 'bootstrap');
                freshHosts[deviceId].pubkey_raw_b64 =
                    verifiedPubkeyRawB64 ?? freshHosts[deviceId].pubkey_raw_b64 ?? null;
                writeHandshakePin(freshHosts[deviceId]);
                await this._commitWorkspaceTrust?.(deviceId, freshHosts[deviceId]);
                if (!ceremonyIsValid()) return false;
                this._knownHostsSave(freshHosts);
                // Best-effort audit breadcrumb (fire-and-forget; server
                // unreachability must not block the UX — §6.8 local-first).
                this._postTrustEvent(
                    deviceId,
                    result === 'skipped' ? 'skipped' : 'bootstrap',
                    fingerprint,
                    opts?.signatureAlgorithm,
                );
                // Spec §9: re-attach the pre-dialog session so the user doesn't
                // have to refresh or switch tabs. Guard with same-sid check so a
                // session created between prompt-open and verify does not get
                // auto-opened in its place.
                if (sidAtPromptOpen
                        && sidAtPromptOpen === this.currentSessionId
                        && typeof this.connectTerminal === 'function') {
                    try { this.connectTerminal(sidAtPromptOpen); } catch { /* best-effort UX */ }
                }
                return true;
            }
            return ceremony.superseded ? 'superseded' : false;
        }

        // action === 'changed' — rotation ceremony (IndexedDB gate + bootstrap
        // fingerprint re-anchoring). Reached both when the fingerprint changed
        // on a legacy (unpinned) entry and when `_verifyAuthReplySignature`
        // reported 'rotated' (valid signature over a different key).
        const gate = await td.canAcceptFingerprintChange(
            deviceId, decision.oldEntry.fingerprint, fingerprint, nowSec
        );
        const model = tofu.buildTofuPromptModel({
            deviceName: incoming.device_name || decision.oldEntry.device_name,
            hostname:   incoming.hostname    || decision.oldEntry.hostname || '',
            oldFp:      decision.oldEntry.fingerprint,
            newFp:      fingerprint,
            firstSeen:  decision.oldEntry.first_seen,
            bootstrap:  false,
        });
        const ceremony = {
            deviceId, verifiedPubkeyRawB64, invalidate: null, superseded: false,
            // issue #3: see the first_seen branch — pending-auth cleanup
            // terminates the ceremony its attempt opened.
            owner: opts?.owner || null,
        };
        const ceremonyIsValid = () => !(opts && typeof opts.isValid === 'function') || !!opts.isValid();
        this._e2eActiveTofuCeremony = ceremony;
        let ok;
        try {
            if (!ceremonyIsValid()) {
                console.warn('E2E: rotation decision for', deviceId, 'stale before modal — auth attempt replaced');
                return false;
            }
            ok = await this._showTofuModal(model, {
                sessionId: opts?.owner?.sessionId,
                gate,
                ephemeral,
                onOpened: (handle) => { ceremony.invalidate = handle.invalidate; },
                userWait: opts?.onUserWait || null,
                onSubmitRotationCommit: async (typedInput) => {
                    // Single strong anchor: the relay-blind bootstrap commit
                    // (omts never sees it, so it cannot forge a matching
                    // fingerprint for a substituted key). The identity trust code
                    // — a plain fingerprint transcription from the device
                    // console — is the fallback for commit-less installs, same
                    // as the bootstrap ceremony. Both anchors bind to this
                    // ceremony's captured key (issue #210 S1).
                    const commit = await this._verifyBootstrapCommit(
                        deviceId, verifiedPubkeyRawB64, typedInput, bootstrapFingerprint,
                    );
                    if (commit.ok) return true;
                    const trustCode = await this._verifyBootstrapTrustCode(
                        verifiedPubkeyRawB64, typedInput,
                    );
                    return trustCode.ok;
                },
            });
        } finally {
            if (this._e2eActiveTofuCeremony === ceremony) {
                this._e2eActiveTofuCeremony = null;
            }
        }
        if (ok) {
            // Re-run the gate INSIDE the record transaction (single
            // readwrite — IndexedDB serializes it against the twin tab's):
            // the ceremony-open check above is stale by the time the user
            // accepts, and recording unconditionally let each accepted twin
            // ceremony burn an extra rolling-cap slot. per_device_locked with
            // the SAME fingerprint means the twin already anchored this exact
            // key — complete our own known_hosts write and proceed without a
            // second log entry. Any other refusal fails closed.
            const rec = await td.recordRotationAcceptance(
                deviceId, fingerprint, Math.floor(Date.now() / 1000),
            );
            if (!rec.ok && !(rec.reason === 'per_device_locked'
                    && rec.recordedFingerprint === fingerprint)) {
                console.error('E2E: rotation acceptance refused by the local gate for', deviceId,
                    '—', rec.reason);
                return false;
            }
            // Same validity + fresh-read discipline as the bootstrap accept:
            // recordRotationAcceptance yielded, so re-verify the attempt and
            // re-read hosts rather than writing over a stale snapshot.
            if (!ceremonyIsValid()) {
                console.warn('E2E: rotation verdict for', deviceId, 'discarded before pin write — auth attempt replaced');
                return false;
            }
            const freshHosts = this._knownHostsLoad();
            const freshKnown = freshHosts[deviceId] || known;
            if (freshKnown?.auth_version === 2 && opts?.authVersion === 1) return false;
            const rotated = {
                ...freshKnown,
                fingerprint: decision.newEntry.fingerprint,
                last_seen: now,
                // device_name / hostname kept from previously-signed entry; a key
                // rotation does not re-sign metadata — that's a separate op (§6.2).
            };
            freshHosts[deviceId] = this.applyBootstrapVerification(rotated, now, 'rotation');
            freshHosts[deviceId].pubkey_raw_b64 =
                verifiedPubkeyRawB64 ?? freshKnown.pubkey_raw_b64 ?? null;
            writeHandshakePin(freshHosts[deviceId]);
            await this._commitWorkspaceTrust?.(deviceId, freshHosts[deviceId]);
            if (!ceremonyIsValid()) return false;
            this._knownHostsSave(freshHosts);
            this._postTrustEvent(deviceId, 'rotation', fingerprint, opts?.signatureAlgorithm);
            return true;
        }
        return ceremony.superseded ? 'superseded' : false;
    }

    // ── TOFU ceremony modal (§6.8) ─────────────────────────────
    //
    // Render the modal and await user verdict. `ctx` carries:
    //   gate:                        { ok:bool, reason?, unlockAt?, cap?, observed? }
    //   ephemeral:                   { persistent: bool }
    //   onSubmitRotationCommit(s):   Promise<bool> — rotation bootstrap-fingerprint verify
    //   onSubmitBootstrapCommit(s):  Promise<bool> — bootstrap fingerprint verify
    //   onSubmitBootstrapTrustCode(s): Promise<bool> — local identity-code verify
    //   onSubmitSkipVerification():  Promise<bool> — opt-in bootstrap-only skip
    async _showTofuModal(model, ctx) {
        return new Promise((resolve) => {
            const tofu = window.__omtTofu;
            const esc = (s) => this._escHtml(s);
            const sid = ctx.sessionId;
            const isSyntheticSid = typeof sid === 'string' && sid.startsWith('@device/');
            const host = (sid && !isSyntheticSid && this._splitView)
                ? ((this._splitPane?.(sid) || this._splitView.panes.get(sid))?.terminal
                    || (ctx.actionContext ? document.body : null))
                : document.body;
            if (!host) {
                resolve(false);
                return;
            }

            document.querySelectorAll('[data-dialog="tofu-ceremony"]').forEach(el => el.remove());

            const overlay = document.createElement('div');
            overlay.className = 'omt-modal-overlay';
            overlay.setAttribute('data-dialog', 'tofu-ceremony');
            if (sid) overlay.dataset.sessionDialogId = sid;

            const prevFpHtml = model.oldFp
                ? '<div style="font-size:12px;color:var(--omt-muted);font-family:monospace">' + this._escHtml(this.t('tofu_modal_prev', { fp: model.oldFp })) + '</div>'
                : '<div style="font-size:12px;color:var(--omt-muted)">' + this._escHtml(this.t('tofu_modal_prev_none')) + '</div>';

            let ephemeralBanner = '';
            if (ctx.ephemeral && ctx.ephemeral.persistent === false) {
                ephemeralBanner =
                    '<div style="background:var(--omt-danger-soft);border:1px solid var(--omt-danger-border);color:var(--omt-danger);'
                    + 'padding:10px 12px;border-radius:4px;margin-bottom:12px;font-size:12px">'
                    + '<strong>' + this._escHtml(this.t('tofu_modal_incognito_title')) + '</strong> '
                    + this._escHtml(this.t('tofu_modal_incognito_body')) + '</div>';
            }

            let gateBanner = '';
            if (ctx.gate && ctx.gate.warn) {
                // The rotation gate warns loudly but never disables Accept: a
                // legitimate re-confirmation (omtc upgrade / reinstall) must
                // not be hostage to a timer — the commit/fingerprint anchors
                // are the trust boundary.
                const warnBanner = (text) =>
                    '<div style="background:var(--omt-danger-soft);border:1px solid var(--omt-danger-border);color:var(--omt-danger);'
                    + 'padding:10px 12px;border-radius:4px;margin-bottom:12px;font-size:12px">'
                    + this._escHtml(text) + '</div>';
                if (ctx.gate.warn.reason === 'per_device_locked') {
                    gateBanner = warnBanner(this.t('tofu_modal_gate_locked'));
                } else if (ctx.gate.warn.reason === 'rolling_cap_exceeded') {
                    gateBanner = warnBanner(this.t('tofu_modal_gate_cap', { count: ctx.gate.warn.cap }));
                }
            }

            // ─── Bootstrap (first-enrollment) vs Rotation (known device, new key)
            //
            // Both verify through the same anchor: the device's bootstrap
            // commit (identity trust code accepted silently as fallback).
            // Bootstrap additionally offers the opt-in skip escape hatch.
            // Rotation used to run an 8-digit challenge-response over an
            // established E2E session — a channel that by definition does not
            // exist for a rotated key (every session was rejected), so it was
            // removed; the commit anchor is the always-available path.
            const skipAllowed = !!(model.skipAllowed && typeof ctx.onSubmitSkipVerification === 'function');

            const instructionHtml = '<div class="tofu-detail" data-tofu-detail="commit">'
                    + '<div class="tofu-detail-title">' + this._escHtml(this.t('tofu_modal_commit_title')) + '</div>'
                    + '<div>' + this._escHtml(this.t('tofu_modal_commit_read', {
                        cmd: 'omtc status',
                        alt: 'omtc tofu',
                    })).replace('omtc status', '<code>omtc status</code>').replace('omtc tofu', '<code>omtc tofu</code>') + '</div>'
                    + '<div class="tofu-muted">' + this._escHtml(this.t('tofu_modal_commit_hint')) + '</div>'
                    + '</div>';

            let bodyHtml;
            if (model.bootstrap) {
                const radioRow = (id, value, label, checked) =>
                    '<label class="tofu-radio-row" for="' + id + '" '
                    + '>'
                    + '<input id="' + id + '" name="tofuAction" type="radio" value="' + value + '" '
                    + (checked ? 'checked ' : '')
                    + '>'
                    + '<span>' + label + '</span></label>';

                bodyHtml =
                    '<div class="tofu-section-title">' + this._escHtml(this.t('tofu_modal_how_title')) + '</div>'
                    + '<div id="tofuRadioGroup">'
                    + radioRow(
                        'tofuRadioCommit', 'commit',
                        this._escHtml(this.t('tofu_modal_radio_commit')),
                        true
                    )
                    + (skipAllowed
                        ? radioRow(
                            'tofuRadioSkip', 'skip',
                            this._escHtml(this.t('tofu_modal_radio_skip')),
                            false
                        )
                        : '')
                    + '</div>'
                    // Conditional sub-content blocks — shown based on selected radio.
                    + '<div id="tofuCommitBlock" style="display:block;margin-top:12px">'
                    + instructionHtml
                    + '<input id="tofuCodeInput" type="text" inputmode="text" maxlength="30"'
                    + ' placeholder="0123456789abcdef" autocomplete="off"'
                    + ' class="tofu-code-input">'
                    + '</div>'
                    + (skipAllowed
                        ? '<div id="tofuSkipBlock" class="tofu-detail tofu-warning" data-tofu-detail="skip" style="display:none">'
                            + '<label>'
                            + '<input id="tofuSkipAck" type="checkbox">'
                            + '<span>' + this._escHtml(this.t('tofu_modal_skip_ack')) + '</span>'
                            + '</label></div>'
                        : '');
            } else {
                // Rotation: key changed on an already-trusted device. Single
                // anchor = the device's bootstrap fingerprint, re-typed by the
                // user (stored-commit auto-accept would degrade this to a
                // click-through). Rejection is the safe default.
                bodyHtml =
                    '<div style="margin-top:16px;font-size:13px;color:var(--omt-text)">'
                    + this._escHtml(this.t('tofu_modal_rotation_intro'))
                    + '</div>'
                    + '<div class="tofu-warning" style="margin-top:10px;padding:10px 12px">'
                    + '<div class="tofu-detail-title">' + this._escHtml(this.t('tofu_modal_rotation_risk_title')) + '</div>'
                    + '<div>' + this._escHtml(this.t('tofu_modal_rotation_risk')) + '</div>'
                    + '</div>'
                    + '<div style="margin-top:12px">'
                    + instructionHtml
                    + '<input id="tofuCodeInput" type="text" inputmode="text" maxlength="30"'
                    + ' placeholder="0123456789abcdef" autocomplete="off"'
                    + ' class="tofu-code-input">'
                    + '</div>';
            }

            // Button row — both bootstrap and rotation provide an explicit bottom
            // Reject button alongside the primary action button, keeping options
            // minimal while letting the user dismiss and retry from the term area.
            const buttonRow = model.bootstrap
                ? '<div class="tofu-btn-row" style="margin-top:16px;display:flex;gap:8px;'
                    + 'flex-wrap:wrap;justify-content:flex-end">'
                    + '<button id="tofuRejectBtn" class="modal-btn" '
                    + 'style="min-height:44px;padding:10px 18px;flex:1 1 auto;max-width:100%">' + this._escHtml(this.t('tofu_modal_reject_btn')) + '</button>'
                    + '<button id="tofuContinueBtn" class="modal-btn primary" '
                    + 'style="min-height:44px;padding:10px 18px;flex:1 1 auto;max-width:100%" disabled>' + this._escHtml(this.t('tofu_modal_continue')) + '</button>'
                    + '</div>'
                : '<div class="tofu-btn-row" style="margin-top:16px;display:flex;gap:8px;'
                    + 'flex-wrap:wrap;justify-content:flex-end">'
                    + '<button id="tofuCancelBtn" class="modal-btn" '
                    + 'style="min-height:44px;padding:10px 18px;flex:1 1 auto;max-width:100%">' + this._escHtml(this.t('tofu_modal_reject')) + '</button>'
                    + '<button id="tofuAcceptBtn" class="modal-btn primary" '
                    + 'style="min-height:44px;padding:10px 18px;flex:1 1 auto;max-width:100%" disabled>' + this._escHtml(this.t('tofu_modal_accept')) + '</button>'
                    + '</div>';

            const actionContext = ctx.actionContext || null;
            const actionContextHtml = actionContext
                ? '<div class="tofu-action-context" data-tofu-action-context="true">'
                    + (actionContext.actionLabel
                        ? '<div><strong>' + this._escHtml(this.t('tofu_ctx_action_label')) + '</strong> '
                            + this._escHtml(actionContext.actionLabel) + '</div>'
                        : '')
                    + '<div><strong>' + this._escHtml(this.t('tofu_ctx_why_label')) + '</strong> '
                        + this._escHtml(actionContext.reason || this.t('tofu_ctx_why_default')) + '</div>'
                    + '<div><strong>' + this._escHtml(this.t('tofu_ctx_scope_label')) + '</strong> '
                        + this._escHtml(actionContext.scopeSummary || this.t('tofu_ctx_scope_default')) + '</div>'
                    + '</div>'
                : '';

            const trustScopeHtml = model.bootstrap
                ? '<div class="tofu-trust-scope" data-tofu-trust-scope="true">'
                    + '<div class="tofu-section-title">' + this._escHtml(this.t('tofu_trust_scope_title')) + '</div>'
                    + '<label class="tofu-radio-row" for="tofuScopePersistent">'
                    + '<input id="tofuScopePersistent" name="tofuTrustScope" type="radio" value="persistent" checked>'
                    + '<span>' + this._escHtml(this.t('tofu_trust_scope_persistent')) + '</span></label>'
                    + '<label class="tofu-radio-row" for="tofuScopeOnce">'
                    + '<input id="tofuScopeOnce" name="tofuTrustScope" type="radio" value="once">'
                    + '<span>' + this._escHtml(this.t('tofu_trust_scope_once')) + '</span></label>'
                    + '</div>'
                : '';

            const title = this.t(model.bootstrap ? 'tofu_modal_title_bootstrap' : 'tofu_modal_title_rotation');
            overlay.innerHTML =
                (globalThis.__omtTrustedHtml || ((v) => v))('<div class="modal-content tofu-modal" role="dialog" aria-label="'
                + esc(title) + '"><h3>' + esc(title) + '</h3>'
                + actionContextHtml
                + ephemeralBanner
                + gateBanner
                + '<div class="tofu-summary">'
                + 'Device "<strong>' + esc(model.deviceName) + '</strong>"'
                + (model.hostname ? ' (' + esc(model.hostname) + ')' : '')
                + ' ' + this._escHtml(this.t(model.bootstrap ? 'tofu_modal_summary_bootstrap' : 'tofu_modal_summary_rotation'))
                + '</div>'
                + prevFpHtml
                + '<div class="tofu-fingerprint">'
                + this._escHtml(this.t('tofu_modal_new', { fp: model.newFp })) + '</div>'
                + bodyHtml
                + trustScopeHtml
                + '<div id="tofuCodeMsg" class="tofu-code-msg"></div>'
                + buttonRow
                + '</div>');
            this._placeSessionDialog(overlay, host);
            const focusInput = !this._splitView || host === document.body || this.currentSessionId === sid;

            const msg       = overlay.querySelector('#tofuCodeMsg');
            const input     = overlay.querySelector('#tofuCodeInput');

            // issue #3 / archive#31: the ceremony input is a user wait —
            // suspend the connect budget while the modal is up, and again
            // whenever a failed verification hands the input back. Async
            // verification itself is machine work and stays on the clock, so
            // a wedged verify callback cannot exempt a session forever.
            // `settled` (codex review F1): once the modal has settled
            // (resolve/reject/invalidate), a LATE verification failure must
            // never re-open a wait token — the modal is gone, nothing would
            // release it.
            let stopInputWait = null;
            let settled = false;
            const startInputWait = () => {
                if (settled || !ctx.userWait || stopInputWait) return;
                stopInputWait = ctx.userWait('trust-input');
            };
            const stopInputWaitNow = () => {
                if (stopInputWait) { stopInputWait(); stopInputWait = null; }
            };

            const cleanup = () => {
                settled = true;
                stopInputWaitNow();
                overlay.remove();
            };

            // Issue #210 S1: let the decision layer terminate this ceremony
            // from outside when the device's identity key changed mid-prompt —
            // resolving as `false` (reject) is the safe default. No-op once the
            // modal already settled (resolve/remove are idempotent).
            if (typeof ctx.onOpened === 'function') {
                ctx.onOpened({
                    invalidate: () => {
                        cleanup();
                        resolve(false);
                    },
                });
            }

            // ── Rotation path (commit-anchor verify) ───────────────────────
            if (!model.bootstrap) {
                const acceptBtn = overlay.querySelector('#tofuAcceptBtn');
                const cancelBtn = overlay.querySelector('#tofuCancelBtn');
                if (focusInput) input?.focus();
                startInputWait();
                input.addEventListener('input', () => {
                    acceptBtn.disabled = !model.acceptEnabled(input.value);
                    msg.textContent = '';
                });
                acceptBtn.addEventListener('click', async () => {
                    acceptBtn.disabled = true;
                    msg.textContent = this.t('tofu_verifying');
                    msg.style.color = 'var(--omt-muted)';
                    stopInputWaitNow(); // verification is machine work — back on the clock
                    try {
                        const ok = await ctx.onSubmitRotationCommit(input.value);
                        if (ok) { cleanup(); resolve(true); }
                        else {
                            msg.style.color = 'var(--omt-danger)';
                            msg.textContent = this.t('tofu_verification_failed');
                            acceptBtn.disabled = false;
                            startInputWait(); // input handed back to the user
                        }
                    } catch (e) {
                        msg.style.color = 'var(--omt-danger)';
                        msg.textContent = this.t('tofu_verification_error', { message: ((e && e.message) || String(e)) });
                        acceptBtn.disabled = false;
                        startInputWait();
                    }
                });
                cancelBtn.addEventListener('click', () => { cleanup(); resolve(false); });
                return;
            }

            // ── Bootstrap path (radio group + Reject / Continue) ──────────
            const rejectBtn   = overlay.querySelector('#tofuRejectBtn');
            const continueBtn = overlay.querySelector('#tofuContinueBtn');
            const radioGroup  = overlay.querySelector('#tofuRadioGroup');
            const commitBlock = overlay.querySelector('#tofuCommitBlock');
            const skipBlock   = overlay.querySelector('#tofuSkipBlock');
            const skipAck     = overlay.querySelector('#tofuSkipAck');
            const scopeWrap   = overlay.querySelector('[data-tofu-trust-scope]');
            const readTrustScope = () => {
                const checked = scopeWrap?.querySelector('input[name="tofuTrustScope"]:checked');
                return checked && checked.value === 'once' ? 'once' : 'persistent';
            };
            if (scopeWrap) {
                scopeWrap.addEventListener('change', () => {
                    ctx.onTrustScopeSelected?.(readTrustScope());
                });
            }

            if (rejectBtn) {
                rejectBtn.addEventListener('click', () => {
                    cleanup();
                    resolve(false);
                });
            }

            const currentAction = () => {
                const checked = radioGroup.querySelector('input[name="tofuAction"]:checked');
                return checked ? checked.value : null;
            };
            const refreshContinue = () => {
                const tofu = window.__omtTofu;
                continueBtn.disabled = !tofu.tofuContinueEnabled({
                    action: currentAction(),
                    input: input ? input.value : '',
                    skipAcked: !!(skipAck && skipAck.checked),
                });
            };

            radioGroup.addEventListener('change', () => {
                const action = currentAction();
                if (commitBlock) commitBlock.style.display = action === 'commit' ? 'block' : 'none';
                if (skipBlock)   skipBlock.style.display   = action === 'skip'   ? 'block' : 'none';
                msg.textContent = '';
                if (action === 'commit' && input) input.focus();
                refreshContinue();
            });
            if (input) {
                input.addEventListener('input', () => {
                    msg.textContent = '';
                    refreshContinue();
                });
            }
            if (skipAck) {
                skipAck.addEventListener('change', () => {
                    msg.textContent = '';
                    refreshContinue();
                });
            }
            if (focusInput) input?.focus();
            refreshContinue();
            startInputWait();

            continueBtn.addEventListener('click', async () => {
                const action = currentAction();
                if (!action) return;
                continueBtn.disabled = true;
                msg.style.color = 'var(--omt-muted)';
                try {
                    if (action === 'reject') {
                        cleanup();
                        resolve(false);
                        return;
                    }
                    if (action === 'skip') {
                        if (!skipAck || !skipAck.checked) {
                            continueBtn.disabled = false;
                            return;
                        }
                        ctx.onTrustScopeSelected?.(readTrustScope());
                        msg.textContent = this.t('tofu_accepting_without_verification');
                        stopInputWaitNow(); // skip-accept processing is machine work
                        const ok = await ctx.onSubmitSkipVerification();
                        if (ok) { cleanup(); resolve('skipped'); }
                        else {
                            msg.style.color = 'var(--omt-danger)';
                            msg.textContent = this.t('tofu_skip_rejected');
                            refreshContinue();
                            startInputWait();
                        }
                        return;
                    }
                    // Bootstrap commit is the primary path. The identity code
                    // remains accepted for omtc 3.40 compatibility.
                    const commit = tofu.validateBootstrapCommitInput(input.value);
                    const trustCode = tofu.validateBootstrapTrustCodeInput(input.value);
                    if (!commit && !trustCode) {
                        msg.style.color = 'var(--omt-danger)';
                        msg.textContent = this.t('tofu_invalid_commit_format');
                        refreshContinue();
                        return;
                    }
                    ctx.onTrustScopeSelected?.(readTrustScope());
                    msg.textContent = this.t('tofu_verifying');
                    stopInputWaitNow(); // verification is machine work — back on the clock
                    const result = commit
                        ? await ctx.onSubmitBootstrapCommit(commit)
                        : await ctx.onSubmitBootstrapTrustCode(trustCode);
                    // Back-compat: callback may return plain boolean (older
                    // tests) or `{ok, reason}` (current verify path).
                    const ok = (typeof result === 'boolean') ? result : !!(result && result.ok);
                    const reason = (result && typeof result === 'object') ? result.reason : null;
                    if (ok) { cleanup(); resolve(true); }
                    else {
                        msg.style.color = 'var(--omt-danger)';
                        const reasonText = {
                            commit_mismatch: this.t('tofu_reason_commit_mismatch'),
                            omtc_upgrade_required: this.t('tofu_reason_omtc_upgrade_required'),
                            resp_bad_shape: this.t('tofu_reason_resp_bad_shape'),
                            bad_commit_format: this.t('tofu_reason_bad_commit_format'),
                            trust_code_mismatch: this.t('tofu_reason_trust_code_mismatch'),
                            bad_trust_code_format: this.t('tofu_reason_bad_trust_code_format'),
                            identity_key_unavailable: this.t('tofu_reason_identity_key_unavailable'),
                            exception: this.t('tofu_reason_exception'),
                        }[reason] || this.t('tofu_reason_unknown');
                        msg.textContent = reasonText;
                        refreshContinue();
                        startInputWait(); // input handed back to the user
                    }
                } catch (e) {
                    msg.style.color = 'var(--omt-danger)';
                    msg.textContent = this.t('tofu_verification_error', { message: ((e && e.message) || String(e)) });
                    refreshContinue();
                    startInputWait();
                }
            });
        });
    }

    _escHtml(s) {
        return String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({
            '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
        }[c]));
    }

    // First-install bootstrap verification. The trust code is a public,
    // domain-separated 128-bit fingerprint of AUTH_REPLY.pubkey_raw. omta
    // computes it locally, so omts has no proof exchange to read or replace.
    async _verifyBootstrapTrustCode(expectedPubkeyRawB64, enteredTrustCode) {
        try {
            const tofu = window.__omtTofu;
            const entered = tofu.validateBootstrapTrustCodeInput(enteredTrustCode);
            if (!entered) {
                return { ok: false, reason: 'bad_trust_code_format' };
            }
            if (!expectedPubkeyRawB64) {
                return { ok: false, reason: 'identity_key_unavailable' };
            }
            const expectedPubkeyRaw = this._u8(this._b64decode(expectedPubkeyRawB64));
            if (expectedPubkeyRaw.length !== 32) {
                return { ok: false, reason: 'identity_key_unavailable' };
            }
            const expected = await tofu.bootstrapTrustCodeFromPubkey(expectedPubkeyRaw);
            return tofu.bootstrapTrustCodesEqual(entered, expected)
                ? { ok: true, reason: 'ok' }
                : { ok: false, reason: 'trust_code_mismatch' };
        } catch (e) {
            console.warn('E2E: bootstrap identity trust verify failed', e);
            return { ok: false, reason: 'exception' };
        }
    }

    // First-install verification for current omtc: omta combines the public
    // key from the identity-bound AUTH reply with the locally entered commit,
    // computes the full fingerprint, then compares it with omtc's value.
    // omts never receives the commit, so after replacing the public key it
    // cannot forge a matching fingerprint. It can only make verification fail.
    //
    // AUTH_REPLY without a bootstrapFingerprint means an omtc older than the
    // proof field. Issue #178 (R7) closed the legacy fallback — a plaintext
    // type 32/33 attestation roundtrip omts could read and relay — so those
    // peers now fail closed: upgrade omtc and retry the first pairing.
    async _verifyBootstrapCommit(
        deviceId,
        expectedPubkeyRawB64,
        commitHex,
        bootstrapFingerprint = null,
    ) {
        try {
            const tofu = window.__omtTofu;
            const expectedCommit = String(commitHex || '').trim().toLowerCase();
            if (!/^[0-9a-f]{16}$/.test(expectedCommit)) {
                return { ok: false, reason: 'bad_commit_format' };
            }
            if (!bootstrapFingerprint || bootstrapFingerprint.length !== 32) {
                // AUTH_REPLY carried no bootstrap proof — omtc predates the
                // fingerprint field. No legacy fallback (issue #178 / R7).
                return { ok: false, reason: 'omtc_upgrade_required' };
            }
            if (!expectedPubkeyRawB64) {
                return { ok: false, reason: 'resp_bad_shape' };
            }
            const expectedPubkeyRaw = this._u8(this._b64decode(expectedPubkeyRawB64));
            if (![32, 97].includes(expectedPubkeyRaw.length)) {
                return { ok: false, reason: 'resp_bad_shape' };
            }
            const locallyComputed = await tofu.bootstrapFingerprintFromCommit(
                expectedPubkeyRaw,
                expectedCommit,
            );
            if (!this._constantTimeEqual(locallyComputed, bootstrapFingerprint)) {
                return { ok: false, reason: 'commit_mismatch' };
            }
            return { ok: true, reason: 'ok' };
        } catch (e) {
            console.warn('E2E: bootstrap commit verify failed', e);
            return { ok: false, reason: 'exception' };
        }
    }

    // ── Key Rotation + Reconnect ───────────────────────────────

    // Handle TYPE_SESSION_KEY:
    //   (a) Initial delivery — shared session_key wrapped under this browser's
    //       TRANSPORT key. session.currentKey is null until this frame arrives.
    //   (b) Rotation — new session_key wrapped under the current session_key.
    //
    // Multi-observer safety: the device wraps the same session_key once per
    // observer, each AAD-bound to the recipient's Ed25519 fingerprint, and the
    // ws relay broadcasts all of them to every observer. We filter by
    // pubkey_fingerprint and silently drop frames addressed to someone else —
    // a decrypt attempt on a mis-addressed frame would always fail the AAD
    // tag, which without this filter was mistaken for "rotation decrypt
    // failed → tear everything down and re-auth" and kicked other observers
    // off the session.
    // #239 R2: bind the approved create to the device this connection
    // actually authenticated. The intent carries the approved device's
    // TOFU-pinned identity key, captured at approval time; `peerPubkeyRaw`
    // is what the AUTH handshake cryptographically verified for THIS
    // socket. The relay-controlled session record's device_id is NOT a
    // binding — omts can rewrite it after AUTH.
    //
    // #239 R2 (review round 2): a null approved key is NOT an auto-pass.
    // An unpinned-at-approval target may only proceed when THIS
    // connection's trust decision was a fresh, user-visible TOFU ceremony
    // (session.tofuFresh, set by the AUTH handler): a silently fast-pathed
    // 'match' against some other device's existing pin is exactly the
    // re-route this gate exists to stop. On success the confirmed key is
    // returned as `freezePubkeyB64` so callers pin it into the intent —
    // a later reconnect (now a fast-path 'match', never fresh) must still
    // pass against the frozen key. An intent carrying neither a key nor
    // the unpinned marker is stale/tampered and fails closed.
    _e2eCreateTargetBinding(sessionId, approvedPubkeyRawB64, approvedUnpinned, approvedDirectFingerprint) {
        const fingerprint = this.terminals?.[sessionId]?.deviceViewerTarget?.fingerprint;
        if (fingerprint || approvedDirectFingerprint) {
            return {
                ok: !!fingerprint && approvedDirectFingerprint === fingerprint
                    && this._e2e?.[sessionId]?.verifiedDeviceFingerprint === fingerprint,
                reason: 'approved device fingerprint does not match the authenticated device',
            };
        }
        const peer = this._e2e?.[sessionId]?.pubkeyRaw;
        if (approvedPubkeyRawB64) {
            if (!peer || ![32, 97].includes(peer.length)) {
                return { ok: false, reason: 'no verified peer identity on this connection' };
            }
            let peerB64;
            try {
                peerB64 = btoa(String.fromCharCode(...peer));
            } catch { return { ok: false, reason: 'peer identity unreadable' }; }
            return peerB64 === approvedPubkeyRawB64
                ? { ok: true }
                : { ok: false, reason: 'approved device key does not match the authenticated peer' };
        }
        if (approvedUnpinned === true) {
            if (!peer || ![32, 97].includes(peer.length) || this._e2e?.[sessionId]?.tofuFresh !== true) {
                return {
                    ok: false,
                    reason: 'approved device had no trust pin and this connection completed no fresh trust ceremony',
                };
            }
            let peerB64;
            try {
                peerB64 = btoa(String.fromCharCode(...peer));
            } catch { return { ok: false, reason: 'peer identity unreadable' }; }
            return { ok: true, freezePubkeyB64: peerB64 };
        }
        return { ok: false, reason: 'approval record carries no target binding (stale or tampered)' };
    }

    async _e2eHandleSessionKey(sessionId, header, body, ws = null) {
        const session = this._e2e?.[sessionId];
        if (!session) {
            // TYPE_SESSION_KEY arrived before TYPE_AUTH_REPLY. Race is legal
            // on high-latency or reordering-prone transports — the device
            // sends both back-to-back after verify + ECDH, but the WS relay
            // offers no ordering guarantee. Queue under the session id so
            // _e2eHandleAuthReply can drain us once transport key is set.
            const entry = this.terminals?.[sessionId];
            const pendingAuth = this.__e2ePending?.[sessionId];
            if (!ws || entry?.ws !== ws || pendingAuth?.ws !== ws) return;
            if (!this.__pendingSessionKeys) this.__pendingSessionKeys = {};
            const q = this.__pendingSessionKeys[sessionId] || [];
            // Bound the queue — legitimate flow has at most a handful of
            // frames; more than that is either a replay or a bug.
            if (q.length < 4) {
                q.push({ header, body, ws });
                this.__pendingSessionKeys[sessionId] = q;
                console.warn('E2E: queued session key pending auth for session', sessionId, 'depth=', q.length);
            } else {
                console.warn('E2E: dropping session key (queue full) for session', sessionId);
            }
            return;
        }
        if (!this._e2eOwnsSessionWs(sessionId, session, ws)) return;

        const P = this._Proto;
        const skBody = P.SessionKeyBody.decode(body);
        const newKv = skBody.kv;
        const encryptedKey = new Uint8Array(skBody.key);
        const fpAad = skBody.pubkeyFingerprint
            ? new Uint8Array(skBody.pubkeyFingerprint)
            : new Uint8Array(0);

        // Recipient filter: if the device tagged the wrap with a fingerprint,
        // drop anything that isn't for us. Empty fingerprint = legacy / not
        // addressed — fall through to the old behavior.
        if (fpAad.length > 0) {
            const mine = this._e2eMyPubkeyRaw(session);
            // B2-a: a session whose snapshot exists but cannot be resolved
            // cannot address ANY frame — and the stall watchdog is only
            // armed after the first SESSION_KEY (terminal.js bind on
            // initial delivery), so silent drops would hang it forever.
            // Fail visibly instead (review round 2).
            const snapshotBroken = Boolean(session?.identity) && !mine;
            if (snapshotBroken) {
                if (!this._e2eOwnsSessionWs(sessionId, session, ws)) return;
                this._e2eReject(sessionId,
                    'E2E: session identity snapshot is unusable — reconnect to re-authenticate',
                    { copyKey: 'overlay_e2e_failed' });
                return;
            }
            if (!mine || mine.length !== fpAad.length || !this._constantTimeEqual(mine, fpAad)) {
                // Silently skip — this wrap is for another observer.
                return;
            }
        }

        // TYPE_SESSION_KEY is ALWAYS wrapped with this connection's transport
        // key. The device has no rotation path that seals under the current
        // session key — every SessionKeyBody is generated in the same branch of
        // handle_type_auth using result.session_key (the per-browser transport
        // key). So we unconditionally unwrap with transportKey.
        if (!session.transportKey) {
            // No transport key yet — auth handshake hasn't completed. Drop.
            return;
        }

        if (encryptedKey.length < 28 + 32) {
            return;
        }
        const nonce = encryptedKey.slice(0, 12);
        const ctWithTag = encryptedKey.slice(12);

        let plainKey;
        try {
            plainKey = await crypto.subtle.decrypt(
                { name: 'AES-GCM', iv: nonce, additionalData: fpAad },
                session.transportKey,
                ctWithTag
            );
        } catch (e) {
            // Decrypt failure is NOT re-auth bait: when two observers in the
            // same browser share an Ed25519 identity, the fingerprint-based
            // recipient filter can't distinguish them, so the ws relay hands
            // us the OTHER observer's wrap. That frame was sealed under a
            // different transport key and legitimately fails our tag check.
            // Silently drop — don't tear down the session.
            return;
        }
        if (!this._e2eOwnsSessionWs(sessionId, session, ws)) return;

        const newKeyBytes = new Uint8Array(plainKey);
        if (newKeyBytes.length !== 32) {
            return;
        }
        const [newAesKey, digest] = await Promise.all([
            crypto.subtle.importKey('raw', newKeyBytes, 'AES-GCM', false, ['encrypt', 'decrypt']),
            crypto.subtle.digest('SHA-256', newKeyBytes),
        ]);
        if (!this._e2eOwnsSessionWs(sessionId, session, ws)) return;

        // Contract §1.2: a session key encrypted for a snapshot that has
        // since been invalidated must not install (r1 F1) — tear down and
        // re-auth under a fresh capture. Ownership first after the await
        // (r2 R2-1): the stale verdict must never touch a newer session.
        const staleSessionIdentity = !!(session.identity
            && !(await this._identitySnapshotCurrent(session.identity)));
        if (!this._e2eOwnsSessionWs(sessionId, session, ws)) return;
        if (staleSessionIdentity) {
            console.warn('E2E: session key for', sessionId,
                'arrived under a stale identity snapshot — re-authenticating');
            this._e2eCleanup(sessionId);
            this._e2eStartAuth(sessionId, ws);
            return;
        }

        const initialDelivery = session.currentKey == null;
        // A wrap can carry the same key bytes under a higher kv. Identify
        // receive state by the unwrapped key so its replay watermark survives
        // redelivery. The send sequence belongs to this AUTH and advances
        // across key updates to keep sender_id || seq nonces unique.
        if (!initialDelivery && newKv <= session.currentKv) {
            console.debug('E2E: session key delivery ignored for', sessionId,
                'kv=' + newKv + ' — sequence kept');
            return;
        }
        const entry = this.terminals[sessionId];
        const fingerprint = new Uint8Array(digest);
        const previous = entry.e2eReceive;
        const sameKey = previous && this._constantTimeEqual(previous.fingerprint, fingerprint);
        if (!sameKey) entry.e2eReceive = { fingerprint, lastSeen: new Map() };
        session.receive = entry.e2eReceive;
        if (initialDelivery || !sameKey) session.currentKey = newAesKey;
        session.currentKv = newKv;
        if (entry.deviceRequestReject) return;

        if (initialDelivery) {
            entry.e2eStatus = 'encrypted';
            entry.e2eReady = true;
            entry.deviceOffline = false;
        }
        if (previous && (initialDelivery || !sameKey)) {
            const detaching = entry.detaching;
            entry.detaching = true;
            try {
                this._p2p?.close(sessionId);
                if (!sameKey) {
                    this._p2pDownlinkDeactivate?.(sessionId);
                    entry._p2pDownlink = null;
                }
                this._resetP2pGrantGate?.(sessionId, entry);
            } finally {
                entry.detaching = detaching;
            }
        }
        if (initialDelivery) {
            if (entry) {
                this._attachDiag?.(sessionId, 'e2e_ready', { via: 'auth' });
                this._noteNetworkInputAvailable?.(sessionId, entry);
                this._e2eClearRejection(sessionId, entry);
                // #208 §4: E2E-ready is the P2P grant re-query point.
                // Frozen view (codex P2-11): a dead row's read-only page
                // must not light up P2P or the Files panel — those are
                // live-session capabilities.
                if (!entry.frozenView) this._maybeQueryP2pGrant?.(sessionId);
                this._appendSessionLoadingStep?.(sessionId, 'E2E authentication complete');
                this._scheduleAttachSnapshotRefresh(sessionId, entry, 'session-key');
                // The floating Files panel defers a session switch's list
                // seed until the data plane is ready — fresh-auth completion
                // is that point (observer resume promotes via
                // _promoteObserverResumeReady instead).
                if (!entry.frozenView) this._seedActiveFilesPanel?.(sessionId);
                this._syncSessionLoadingVisibility?.(sessionId, entry);
                this._maybeCompleteReconnectAttempt?.(sessionId, entry);
            }

            // Stall detection: arm on first real session key only.
            this._e2eBindStallRecovery(sessionId, ws, true);

            this._e2eUpdateIcon(sessionId);
            console.log('E2E: session key installed for', sessionId, 'kv=' + newKv);

            // Starting sessions still need a TYPE_CREATE to actually spawn
            // the PTY. Emit it now that the shared session key is in place
            // (server can no longer synthesize this — spec §6.1 Class A).
            //
            // SECURITY (codex audit 2026-09-11 #1): the spawn parameters come
            // ONLY from this browser's local create intent — the agent's
            // pending create (#211) or the human create record registered at
            // POST time (_registerLocalCreate). The server record is a
            // lifecycle hint only (which sessions exist and their status);
            // its cmd/args/cwd/env are NEVER consumed, so a compromised omts
            // cannot manufacture a spawn by rewriting the record. A session
            // without local intent is left "starting" for the stall detector
            // to recycle — no spawn without a user decision on THIS browser.
            // The record is still refetched on a lookup miss: its status gate
            // keeps a record that already left "starting" from being re-fired.
            let sess = this.sessions?.find(s => s.id === sessionId);
            if (!sess) {
                await this.fetchSessions();
                if (!this._e2eOwnsSessionWs(sessionId, session, ws)) return;
                sess = this.sessions?.find(s => s.id === sessionId);
            }
            if (!sess) {
                console.warn('E2E: session record missing after refetch —',
                    sessionId, 'will not spawn without a verifiable target device');
            }
            if (!sess || sess.status === 'starting' || !sess.status) {
                const entry2 = this.terminals[sessionId];
                const term = entry2?.term;
                const cols = (term && term.cols) ? term.cols : 80;
                const rows = (term && term.rows) ? term.rows : 24;
                // #211: agent creation provenance. Peek FIRST (a just-expired
                // pending marks the attempt abandoned synchronously), then
                // decide: abandoned attempts must NOT spawn — the attempt is
                // dead, so its session does not spawn. codex rounds 2-3.
                const pendingCreate = this._agentPendingCreateFor?.(sessionId) || null;
                const localCreate = !pendingCreate
                    && typeof this._peekLocalCreate === 'function'
                    ? this._peekLocalCreate(sessionId) : null;
                // Audit #1 round-2 (codex): the intent record carries the
                // device the user picked; omts must not be able to re-route
                // the session onto another trusted device and have this
                // browser execute the command there. The record's deviceId
                // must equal the record we just fetched; combined with the
                // E2E handshake (which verifies the device signature against
                // THIS device id's TOFU pin), a re-route cannot pass both.
                const deviceMismatch = !!(localCreate && sess && localCreate.deviceId
                    && sess.device_id && localCreate.deviceId !== sess.device_id);
                // #239 R2: the pending's approved device key must equal the
                // peer this connection verified — a CREATE may not execute
                // on a device the user did not approve, even when the relay
                // re-routed the attach before the handshake completed.
                const agentBind = pendingCreate
                    ? this._e2eCreateTargetBinding(sessionId, pendingCreate.approvedPubkeyRawB64,
                        pendingCreate.approvedUnpinned === true)
                    : null;
                if (this._agentCreateAbandoned?.(sessionId) === true) {
                    console.warn('E2E: create for', sessionId,
                        'was abandoned by its agent — skipping TYPE_CREATE');
                } else if (pendingCreate && agentBind && !agentBind.ok) {
                    console.warn('E2E: TYPE_CREATE refused for', sessionId,
                        '—', agentBind.reason);
                    this._agentMarkCreateAbandoned?.(sessionId);
                    this._appendSessionLoadingStep?.(sessionId,
                        'Create refused: the connected device is not the approved one');
                } else if (pendingCreate) {
                    // #239 R2 round 2: an unpinned-at-approval target bound
                    // via a fresh ceremony freezes the confirmed key into the
                    // pending — a reconnect's fast-path 'match' retry must
                    // then pass a normal key comparison, not look for a fresh
                    // ceremony that can never happen twice.
                    if (agentBind && agentBind.ok && agentBind.freezePubkeyB64) {
                        this._agentFreezeApprovedPubkey?.(sessionId, agentBind.freezePubkeyB64);
                    }
                    const createOpts = { ...pendingCreate.params, cols, rows, nonce: pendingCreate.nonce };
                    try {
                        this._sendCreate(sessionId, createOpts, entry2?.ws);
                        console.log('E2E: TYPE_CREATE sent for starting session', sessionId,
                            '(agent nonce #211)');
                    } catch (e) {
                        console.error('E2E: failed to send TYPE_CREATE:', e);
                    }
                } else if (localCreate && deviceMismatch) {
                    console.warn('E2E: create intent for', sessionId, 'targets',
                        localCreate.deviceId, 'but the session now points at',
                        sess.device_id, '— refusing to spawn on a re-routed device');
                    this._appendSessionLoadingStep?.(sessionId,
                        'Create refused: session moved to a different device');
                } else if (localCreate) {
                    // #239 R2: cryptographic target binding — the relay can
                    // rewrite the RECORD (the check above), but it cannot
                    // forge the peer key the handshake verified. Refuse (and
                    // keep the intent) when the authenticated peer is not
                    // the approved device; a later legitimate reconnect to
                    // the approved device can still fire it.
                    const localBind = this._e2eCreateTargetBinding(
                        sessionId, localCreate.approvedPubkeyRawB64,
                        localCreate.approvedUnpinned === true, localCreate.approvedDirectFingerprint);
                    if (localBind.ok && localBind.freezePubkeyB64) {
                        // #239 R2 round 2: freeze the ceremony-confirmed key
                        // (see the agent branch above) so a reconnect retry
                        // compares keys instead of requiring a second
                        // ceremony.
                        this._freezeLocalCreatePubkey?.(sessionId, localBind.freezePubkeyB64);
                    }
                    if (!localBind.ok) {
                        console.warn('E2E: TYPE_CREATE refused for', sessionId,
                            '—', localBind.reason);
                        this._appendSessionLoadingStep?.(sessionId,
                            'Create refused: the connected device is not the approved one');
                    } else if (!sess) {
                        // Intent exists but the record is hidden: no
                        // verifiable target device, refuse.
                        console.warn('E2E: create intent for', sessionId,
                            'cannot be verified against the session record — not spawning');
                    } else {
                        const createOpts = {
                            cmd: localCreate.cmd || '',
                            args: localCreate.args || '',
                            cwd: localCreate.cwd || '',
                            cols, rows,
                            name: localCreate.name || '',
                        };
                        // ONE execution per user confirmation (audit #1
                        // round-2): consume as soon as the frame enters the
                        // encrypted send queue, so two windows can never both
                        // spend the same confirmation (delaying consumption to
                        // the async settle would widen exactly that window).
                        // But an ALREADY-DEAD socket / missing key makes
                        // _sendCreate return false without throwing — the old
                        // unconditional forget burned the confirmation and
                        // left the session starting forever. Keep the intent
                        // in that case; the next handshake retries it.
                        let enqueued = false;
                        try {
                            enqueued = this._sendCreate(sessionId, createOpts, entry2?.ws);
                        } catch (e) {
                            console.error('E2E: failed to send TYPE_CREATE:', e);
                        }
                        if (enqueued) {
                            this._forgetLocalCreate?.(sessionId);
                            this._scheduleSessionBootstrapInput?.(sessionId, 1500);
                            console.log('E2E: TYPE_CREATE enqueued for starting session', sessionId,
                                '(local create intent, now consumed)');
                        } else {
                            console.warn('E2E: TYPE_CREATE not enqueued for', sessionId,
                                '— keeping the local create intent for the next handshake');
                        }
                    }
                } else {
                    // A miss here is a product-level dead end (the session
                    // stays starting), and the two causes look identical in
                    // the log: the record was never written (storage failing
                    // silently) vs it was pruned/consumed. Carry a compact
                    // storage snapshot so one reproduction tells them apart.
                    let storageDiag = null;
                    try {
                        const raw = localStorage.getItem('terminalPendingCreates');
                        storageDiag = {
                            rawLen: raw === null ? -1 : raw.length,
                            keys: raw ? Object.keys(JSON.parse(raw)).map((k) => String(k).slice(0, 8)) : [],
                        };
                    } catch (err) {
                        // Name only: engine messages can embed the malformed
                        // JSON (and thus the user's create parameters).
                        storageDiag = { err: String((err && err.name) || 'Error') };
                    }
                    console.warn('E2E: no local create intent for', sessionId,
                        '— NOT spawning from the server record (audit #1)', storageDiag);
                    this._appendSessionLoadingStep?.(sessionId,
                        'Waiting for the creating browser (no local create intent on this page)');
                }
            }
        } else {
            if (!sameKey && !entry.frozenView) this._maybeQueryP2pGrant?.(sessionId);
            console.log('E2E: session key refreshed for', sessionId, 'kv=' + newKv);
        }
    }

    // Handle TYPE_REKEY reply: reconnect with token.
    async _e2eHandleRekey(sessionId, header, body, ws = null) {
        const P = this._Proto;
        const rekeyBody = P.RekeyBody.decode(body);
        const entry = this.terminals?.[sessionId];
        const pending = entry?.e2ePendingRekey;
        const session = this._e2e?.[sessionId];
        const replySenderId = Number(rekeyBody.senderId || 0);
        const replyNonce = this._u8(rekeyBody.ecdhPubEcho);
        if (!pending
            || entry?.ws !== ws
            || pending.ws !== ws
            || pending.senderId !== replySenderId
            || !pending.nonce
            || !this._constantTimeEqual(replyNonce, this._u8(pending.nonce))) return;
        // Contract §1.2: a rebind between the token sign and this reply
        // invalidates the rekey — fall back to a full AUTH with a fresh
        // capture instead of refreshing tokens under a dead snapshot (r1 F1).
        // The pending stays until AFTER the await: a newer rekey replaces
        // entry.e2ePendingRekey, and the stale verdict of THIS reply must
        // not consume it (r2 R2-1).
        const staleRekey = !!(pending.capturedIdentity
            && !(await this._identitySnapshotCurrent(pending.capturedIdentity)));
        if (this.terminals?.[sessionId] !== entry || entry.ws !== ws
            || entry.e2ePendingRekey !== pending || this._e2e?.[sessionId] !== session) return;
        this._e2eClearPendingRekey(entry);
        if (staleRekey) {
            if (entry?.ws === ws) {
                this._e2eCleanup(sessionId);
                this._e2eStartAuth(sessionId, ws);
            }
            return;
        }

        if (header.status === 'unauthorized' || header.status === 'expired') {
            console.log('E2E: rekey rejected for', sessionId, '- falling back to full auth');
            if (entry?.ws === ws) {
                this._e2eCleanup(sessionId);
                this._e2eStartAuth(sessionId, ws);
            }
            return;
        }

        if (session && rekeyBody.newReconnectToken) {
            session.reconnectToken = new Uint8Array(rekeyBody.newReconnectToken);
            if (rekeyBody.senderId) session.senderId = rekeyBody.senderId;
            session.ownerWs = ws;

            // Mark as ready
            const entry = this.terminals[sessionId];
            if (entry) {
                entry.e2eStatus = 'encrypted';
                entry.e2eReady = true;
                // Latch clear, same as the fresh-auth completion above: the
                // rekey's accepted reply is the device answering on THIS ws
                // (2026-09-21 flap — an empty-replay resume never sees a
                // relayed data frame to clear the verdict on its own).
                entry.deviceOffline = false;
                this._attachDiag?.(sessionId, 'e2e_ready', { via: 'rekey' });
                this._noteNetworkInputAvailable?.(sessionId, entry);
                this._e2eClearRejection(sessionId, entry);
                // #208 §4: E2E-ready is the P2P grant re-query point.
                this._maybeQueryP2pGrant?.(sessionId);
                this._appendSessionLoadingStep?.(sessionId, 'E2E authentication complete');
                this._scheduleAttachSnapshotRefresh(sessionId, entry, 'rekey');
                // F5/impl-review R3: this rekey path restores E2E on a
                // FRESH observer without passing through the hello-ack
                // promote point — a fallback's retained unacked tail must
                // flush here too, or it rides no path at all.
                this._p2p?.replayUnackedOnWs?.(sessionId);
                this._syncSessionLoadingVisibility?.(sessionId, entry);
                this._maybeCompleteReconnectAttempt?.(sessionId, entry);
            }
            this._e2eBindStallRecovery(sessionId, ws, true);
            this._e2eUpdateIcon(sessionId);
            console.log('E2E: rekey success for', sessionId);
        }
    }

    // Attempt 0-RTT reconnect using stored reconnect token.
    // Returns true if rekey was sent, false if falling back to full auth.
    // B2-a: the reconnect token is bound to the identity pubkey that issued
    // it (omtc verifies REKEY signatures with the cached verifying key).
    // "Current identity" mirrors _signWithIdentity's source selection: the
    // native bridge signs with the native identity (whose raw pubkey
    // `_userKeyPub` the reset/import/unlock paths keep current), everything
    // else signs with the browser JWK — so delete+recreate is caught too
    // (review round 2). Comparison is on the parsed raw key, so a
    // comment-only edit never looks like an identity change. Unknown
    // identities return true (try as before — the server rejects mismatched
    // signatures, so this guard is a doomed-round-trip optimiser, not the
    // correctness boundary).
    async _e2eIdentityMatchesToken(session) {
        if (!session?.identity) return true; // no snapshot → legacy path
        // B2-a registry branch (contract §1.2): the device's CURRENT
        // effective (keyId, version) must still equal what the session
        // captured — a rebind, a default switch or an A→B→A round trip all
        // make the token attempt unwinnable. Registry absent → fall through
        // to the pubkey compare below.
        if (session.identity.scope) {
            // R5-1: the FULL freshness discipline (account generation, scope
            // ownership, version) — a token whose snapshot died across a
            // logout/re-login or account switch must never be signed.
            try {
                return await this._identitySnapshotCurrent(session.identity);
            } catch (_) {
                return false;
            }
        }
        if (session.authVersion === 2 && !(this._nativeIdentityBridge || this._isTauri)) {
            try {
                const current = this._connectionPublicKey(this._identity?.publicKey);
                return current.algorithm === session.browserSignature
                    && this._constantTimeEqual(current.raw, session.identity.pubkeyRaw);
            } catch (_) { return false; }
        }
        let want = null;
        if (this._nativeIdentityBridge || this._isTauri) {
            want = this._userKeyPub;
        } else if (this._identity?.privateKeyJwk?.x) {
            try {
                let b64 = String(this._identity.privateKeyJwk.x)
                    .replace(/-/g, '+').replace(/_/g, '/');
                const pad = b64.length % 4;
                if (pad === 2) b64 += '==';
                else if (pad === 3) b64 += '=';
                want = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
            } catch (e) {
                want = null;
            }
        } else {
            want = this._userKeyPub;
        }
        if (!(want instanceof Uint8Array) || want.length !== 32) return true;
        let had = session.identity.pubkeyRaw;
        if (!(had instanceof Uint8Array) || had.length !== 32) {
            try {
                had = this._ed25519RawFromOpenSshPublicKey(session.identity.pubkeySsh);
            } catch (e) {
                had = null;
            }
        }
        if (!(had instanceof Uint8Array) || had.length !== 32) return true;
        return this._constantTimeEqual(had, want);
    }

    async _e2eTryReconnect(sessionId, ws) {
        const session = this._e2e?.[sessionId];
        if (!session?.reconnectToken || !session.currentKey) return false;
        const entry = this.terminals?.[sessionId];
        const senderId = Number(session.senderId || 0);
        if (!entry || entry.ws !== ws || !Number.isInteger(senderId) || senderId <= 0) return false;
        // B2-a: a captured identity that no longer matches the current one
        // makes the token attempt unwinnable — full AUTH instead.
        if (!(await this._e2eIdentityMatchesToken(session))) {
            this._appendSessionLoadingStep?.(sessionId, 'E2E identity changed, re-authenticating');
            return false;
        }
        this._appendSessionLoadingStep?.(sessionId, 'Trying E2E resume');

        // Bind the reply to this exact request. REKEY replies are broadcast to
        // every observer, so sender_id alone is not sufficient correlation.
        const rekeyNonce = crypto.getRandomValues(new Uint8Array(32));

        const enc = new TextEncoder();
        const domain = session.authVersion === 2
            ? this._authBytes(enc.encode('omt-terminal-auth-v2-rekey'), Uint8Array.of(session.browserSignature))
            : new Uint8Array(0);
        const signMsg = this._authBytes(domain, session.reconnectToken, rekeyNonce,
            enc.encode(this.terminals?.[sessionId]?.wireSessionId || sessionId));
        let signature;
        try {
            signature = await this._signWithIdentity(
                signMsg, session.identity?.keyRef || null);
        } catch (e) {
            // r7 R7-1: ownership FIRST — a session replaced while this sign
            // ran must never see this flow's late cancel/IPC error (the
            // caller's reject would destroy the replacement). A still-owned
            // cancellation stays a cancellation; a binding that moved between
            // the check above and this sign is refused by native and falls
            // back to a full AUTH with a fresh capture.
            if (!entry || entry.ws !== ws || this._e2e?.[sessionId] !== session) {
                return false;
            }
            const cls = this._classifyIdentityError(e);
            if (cls === 'binding_changed' || cls === 'context_required' || cls === 'key_not_found') {
                return false;
            }
            throw e;
        }

        // R5-1: native cannot un-sign — the rekey frame must not leave for
        // a snapshot that died while the signature was computed. The WS
        // bond is re-claimed after the await (same check as this fn's
        // entry: entry.ws === ws; session.ownerWs still points at the OLD
        // connection until THIS rekey completes, so it must not gate here).
        const staleRekeySign = !!(session.identity
            && !(await this._identitySnapshotCurrent(session.identity)));
        if (!entry || entry.ws !== ws) return false;
        // r6 R6-1: a replaced session object means another flow owns this
        // sid — this attempt ends silently (the caller also guards before
        // treating false as a full-AUTH fallback).
        if (this._e2e?.[sessionId] !== session) return false;
        if (staleRekeySign) return false;

        const P = this._Proto;
        const rekeyBody = P.RekeyBody.create({
            reconnectToken: session.reconnectToken,
            senderId,
            ecdhPub: rekeyNonce,
            signature: signature,
        });
        const body = P.RekeyBody.encode(rekeyBody).finish();
        const frame = this._encodeFrame({
            sid: sessionId,
            type: P.MsgType.TYPE_REKEY,
        }, body);
        if (entry.ws === ws && ws.readyState === WebSocket.OPEN) {
            this._e2eClearPendingRekey(entry);
            const pending = {
                ws, senderId, nonce: rekeyNonce.slice(), timeoutTimer: null,
                // The snapshot the token was issued under — the reply may
                // not commit session state if the binding moved meanwhile
                // (r1 F1).
                capturedIdentity: session.identity || null,
            };
            entry.e2ePendingRekey = pending;
            pending.timeoutTimer = setTimeout(() => {
                if (entry.e2ePendingRekey !== pending || entry.ws !== ws) return;
                this._e2eClearPendingRekey(entry);
                this._appendSessionLoadingStep?.(sessionId, 'E2E resume timed out, retrying authentication');
                this._e2eCleanup(sessionId);
                if (entry.ws === ws && ws.readyState === WebSocket.OPEN) {
                    this._e2eStartAuth(sessionId, ws);
                }
            }, this._e2eRekeyReplyTimeoutMs);
            try {
                ws.send(frame);
            } catch (error) {
                this._e2eClearPendingRekey(entry);
                throw error;
            }
            return true;
        }
        return false;
    }

    // ── Replay Protection ──────────────────────────────────────

    // Check incoming frame sequence number against last-seen per key and sender.
    // Returns false if the seq is a replay (seq <= last seen). This is only a
    // preflight check: callers must commit the seq after authenticated decrypt
    // succeeds, otherwise a forged frame could burn a future valid seq.
    _e2eCheckSeq(session, senderId, seq) {
        const lastSeen = session.receive.lastSeen.get(senderId);
        if (lastSeen !== undefined && seq <= lastSeen) {
            console.warn('Replay detected: sid=' + session.sessionId + ' sender=' + senderId + ' seq=' + seq + ' <= last=' + lastSeen);
            return false;
        }
        return true;
    }

    // Advance replay state after the encrypted frame has authenticated and
    // decrypted successfully.
    _e2eCommitSeq(session, senderId, seq) {
        session.receive.lastSeen.set(senderId, seq);
    }
