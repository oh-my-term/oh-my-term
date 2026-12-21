import { webcrypto } from 'node:crypto';
import { setImmediate as nextTurn } from 'node:timers/promises';
import { afterAll, vi } from 'vitest';

// Some event handlers start real WebCrypto work without returning a promise.
// Drain the digests and any follow-up work started while processing their results.
export function trackDigests() {
    const inFlight = new Set();
    const digest = webcrypto.subtle.digest.bind(webcrypto.subtle);
    const spy = vi.spyOn(webcrypto.subtle, 'digest').mockImplementation(async (...args) => {
        const task = digest(...args);
        inFlight.add(task);
        try {
            return await task;
        } finally {
            inFlight.delete(task);
        }
    });
    afterAll(() => spy.mockRestore());

    return async function settle() {
        await nextTurn();
        while (inFlight.size) {
            await Promise.allSettled(inFlight);
            await nextTurn();
        }
    };
}
