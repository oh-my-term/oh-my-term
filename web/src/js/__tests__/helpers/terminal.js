import { fragmentClass, readSource } from './source.js';

export const termSrc = readSource('js/terminal.js');
export const terminal = fragmentClass(termSrc).prototype;
