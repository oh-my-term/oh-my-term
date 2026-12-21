// Minimal LZ4 block codec compatible with lz4_flex compress_prepend_size format.
// NOT a class method — must live in a separate <script> block as a global.
const LZ4 = {
    // Decompress lz4_flex format: [4-byte LE uncompressed_size][LZ4 block data]
    decompress(input) {
        if (input.length < 4) throw new Error('LZ4: input too short');
        const view = new DataView(input.buffer, input.byteOffset, input.byteLength);
        const uncompressedSize = view.getUint32(0, true); // LE
        // Prevent OOM from malicious size claims (max 16 MB)
        if (uncompressedSize > 16 * 1024 * 1024) {
            throw new Error('LZ4: uncompressed size exceeds maximum (' + uncompressedSize + ' > 16MB)');
        }
        const src = input.subarray(4);
        return this._decompressBlock(src, uncompressedSize);
    },

    // Compress to lz4_flex format: [4-byte LE uncompressed_size][LZ4 block data]
    compress(input) {
        const compressed = this._compressBlock(input);
        const result = new Uint8Array(4 + compressed.length);
        const view = new DataView(result.buffer);
        view.setUint32(0, input.length, true); // LE
        result.set(compressed, 4);
        return result;
    },

    _decompressBlock(src, uncompressedSize) {
        const dst = new Uint8Array(uncompressedSize);
        let si = 0, di = 0;
        while (si < src.length) {
            const token = src[si++];
            // Literal length
            let litLen = (token >> 4) & 0xF;
            if (litLen === 15) {
                let b;
                do { b = src[si++]; litLen += b; } while (b === 255);
            }
            // Copy literals
            dst.set(src.subarray(si, si + litLen), di);
            si += litLen;
            di += litLen;
            if (di >= uncompressedSize) break;
            // Match offset (2-byte LE)
            const offset = src[si] | (src[si + 1] << 8);
            si += 2;
            // Match length
            let matchLen = (token & 0xF) + 4;
            if ((token & 0xF) === 15) {
                let b;
                do { b = src[si++]; matchLen += b; } while (b === 255);
            }
            // Copy match (may overlap — byte-by-byte for overlapping copies)
            let matchPos = di - offset;
            for (let i = 0; i < matchLen; i++) {
                dst[di++] = dst[matchPos++];
            }
        }
        return dst;
    },

    _compressBlock(src) {
        // Simple LZ4 compressor using hash table for match finding
        if (src.length === 0) return new Uint8Array(0);
        if (src.length < 13) {
            // Too short to compress — emit as all-literals
            return this._emitFinalLiteralsAsArray(src);
        }

        const hashTable = new Int32Array(65536).fill(-1);
        const dst = [];
        let anchor = 0; // start of pending literals
        let si = 0;
        const srcEnd = src.length;
        const matchLimit = srcEnd - 12; // last 12 bytes are always literals (LZ4 requirement)

        while (si < matchLimit) {
            const hash = this._hash4(src, si);
            const ref = hashTable[hash];
            hashTable[hash] = si;

            if (ref >= 0 && si - ref <= 65535 && src[ref] === src[si] && src[ref+1] === src[si+1] && src[ref+2] === src[si+2] && src[ref+3] === src[si+3]) {
                // Found match — emit pending literals + match
                const litLen = si - anchor;
                let matchLen = 4;
                while (si + matchLen < srcEnd && src[ref + matchLen] === src[si + matchLen]) matchLen++;
                const offset = si - ref;

                this._emitToken(dst, litLen, matchLen - 4, src, anchor, offset);
                si += matchLen;
                anchor = si;
            } else {
                si++;
            }
        }

        // Emit remaining literals (last match to end)
        const lastLit = src.subarray(anchor);
        this._emitFinalLiterals(dst, lastLit);
        return new Uint8Array(dst);
    },

    _hash4(src, pos) {
        return ((src[pos] | (src[pos+1] << 8) | (src[pos+2] << 16) | (src[pos+3] << 24)) * 2654435761 >>> 0) >> 16;
    },

    _emitToken(dst, litLen, matchLenMinus4, src, litStart, offset) {
        let token = 0;
        // Literal length
        if (litLen >= 15) {
            token |= (15 << 4);
        } else {
            token |= (litLen << 4);
        }
        // Match length
        if (matchLenMinus4 >= 15) {
            token |= 15;
        } else {
            token |= matchLenMinus4;
        }
        dst.push(token);
        // Extended literal length
        if (litLen >= 15) {
            let rem = litLen - 15;
            while (rem >= 255) { dst.push(255); rem -= 255; }
            dst.push(rem);
        }
        // Literals
        for (let i = 0; i < litLen; i++) dst.push(src[litStart + i]);
        // Offset (2-byte LE)
        dst.push(offset & 0xFF);
        dst.push((offset >> 8) & 0xFF);
        // Extended match length
        if (matchLenMinus4 >= 15) {
            let rem = matchLenMinus4 - 15;
            while (rem >= 255) { dst.push(255); rem -= 255; }
            dst.push(rem);
        }
    },

    _emitFinalLiterals(dst, literals) {
        const litLen = literals.length;
        let token;
        if (litLen >= 15) {
            token = (15 << 4);
            dst.push(token);
            let rem = litLen - 15;
            while (rem >= 255) { dst.push(255); rem -= 255; }
            dst.push(rem);
        } else {
            token = (litLen << 4);
            dst.push(token);
        }
        for (let i = 0; i < litLen; i++) dst.push(literals[i]);
    },

    _emitFinalLiteralsAsArray(src) {
        const dst = [];
        this._emitFinalLiterals(dst, src);
        return new Uint8Array(dst);
    }
};
