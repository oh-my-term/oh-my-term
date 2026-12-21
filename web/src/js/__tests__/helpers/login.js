import { vi } from 'vitest';
import { fragmentClass, readSource } from './source.js';

const App = fragmentClass(...['app', 'settings', 'utils'].map(name => readSource(`js/${name}.js`)));

export function loginApp() {
    vi.stubGlobal('StallDetector', class {});
    return new App();
}
