import { fragmentClass, readSource } from './source.js';

export const sessionsSrc = readSource('js/sessions.js');
export const sessionMethods = fragmentClass(sessionsSrc).prototype;
