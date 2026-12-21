// Cross-language byte-equality vectors (#66 phase 12).
//
// The hex outputs below are produced by running:
//
//     cargo test -p omt-common --test rename_intent_cross_lang -- --nocapture
//
// (see crates/omt-common/tests/rename_intent_cross_lang.rs). If the
// canonicalIntentMessage layout changes on either side, regenerate
// from Rust and update both halves in lockstep — otherwise this test
// trips and prevents a wire-incompatible release from shipping.

import { describe, it, expect } from 'vitest';
import { canonicalIntentMessage } from '../rename_intent.js';

function fixedNonce(b) {
    return new Uint8Array(16).fill(b);
}

function bytesToHex(u8) {
    let s = '';
    for (let i = 0; i < u8.length; i++) {
        s += u8[i].toString(16).padStart(2, '0');
    }
    return s;
}

const VECTORS = [
    {
        name: 'simple-ascii',
        args: {
            scope: 'device',
            scope_id: 'd1',
            field: 'name',
            new_value: 'prod-db',
            prior_rev: 7n,
            nonce: fixedNonce(0x42),
            issued_at: 1_700_000_000n,
        },
        expected:
            '6f6d742d76332d72656e616d652d696e74656e740000066465766963650002643100046e616d650000000770726f642d6462000000000000000742424242424242424242424242424242000000006553f100',
    },
    {
        name: 'untrimmed-becomes-trimmed',
        args: {
            scope: 'device',
            scope_id: 'd1',
            field: 'name',
            new_value: '  prod-db  ',
            prior_rev: 7n,
            nonce: fixedNonce(0x42),
            issued_at: 1_700_000_000n,
        },
        expected:
            '6f6d742d76332d72656e616d652d696e74656e740000066465766963650002643100046e616d650000000770726f642d6462000000000000000742424242424242424242424242424242000000006553f100',
    },
    {
        name: 'nfd-becomes-nfc',
        args: {
            scope: 'device',
            scope_id: 'd1',
            field: 'name',
            new_value: 'cafe\u{0301}',
            prior_rev: 1n,
            nonce: fixedNonce(0xab),
            issued_at: 1_700_000_001n,
        },
        expected:
            '6f6d742d76332d72656e616d652d696e74656e740000066465766963650002643100046e616d6500000005636166c3a90000000000000001abababababababababababababababab000000006553f101',
    },
    {
        name: 'session-scope',
        args: {
            scope: 'session',
            scope_id: 'sess1',
            field: 'name',
            new_value: 'prod-db',
            prior_rev: 0n,
            nonce: fixedNonce(0x00),
            issued_at: 0n,
        },
        expected:
            '6f6d742d76332d72656e616d652d696e74656e7400000773657373696f6e0005736573733100046e616d650000000770726f642d64620000000000000000000000000000000000000000000000000000000000000000',
    },
    {
        name: 'max-rev',
        args: {
            scope: 'device',
            scope_id: 'd1',
            field: 'name',
            new_value: 'x',
            prior_rev: 0xffffffffffffffffn, // u64::MAX
            nonce: fixedNonce(0xff),
            issued_at: 0x7fffffffffffffffn, // i64::MAX
        },
        expected:
            '6f6d742d76332d72656e616d652d696e74656e740000066465766963650002643100046e616d650000000178ffffffffffffffffffffffffffffffffffffffffffffffff7fffffffffffffff',
    },
];

describe('rename-intent cross-language byte equality', () => {
    for (const vec of VECTORS) {
        it(`vector "${vec.name}" matches Rust canonical_intent_message`, () => {
            const bytes = canonicalIntentMessage(vec.args);
            expect(bytesToHex(bytes)).toBe(vec.expected);
        });
    }
});
