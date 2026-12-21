import { onTestFinished, vi } from 'vitest';

// Removing a modal or keyboard does not release handlers on document or window.
export function trackDomListeners() {
    for (const target of [document, window]) {
        const listeners = vi.spyOn(target, 'addEventListener');
        onTestFinished(() => {
            for (const args of listeners.mock.calls) target.removeEventListener(...args);
            listeners.mockRestore();
        });
    }
}
