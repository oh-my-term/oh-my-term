import { readFileSync } from 'node:fs';
import { join } from 'node:path';

const webSource = join(import.meta.dirname, '../../..');

export function readSource(file) {
    return readFileSync(join(webSource, file), 'utf8');
}

export function fragmentClass(...sources) {
    return new Function(`return class { ${sources.join('\n')} }`)();
}
