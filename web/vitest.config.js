import { defineConfig } from 'vitest/config';

export default defineConfig({
  test: {
    pool: 'threads',
    include: ['src/js/__tests__/**/*.test.js'],
    setupFiles: ['src/js/__tests__/helpers/omt_i18n_setup.js'],
  },
});
