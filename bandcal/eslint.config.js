import eslint from '@eslint/js';
import tseslint from 'typescript-eslint';
import reactHooks from 'eslint-plugin-react-hooks';
import jsxA11y from 'eslint-plugin-jsx-a11y';
import eslintConfigPrettier from 'eslint-config-prettier';

export default [
  // Global ignores (must be standalone object with only 'ignores' key)
  {
    ignores: ['dist/', 'src-tauri/', 'node_modules/', '*.config.*'],
  },
  // Base JS recommended rules
  eslint.configs.recommended,
  // TypeScript type-checked rules
  ...tseslint.configs.recommendedTypeChecked,
  // Parser options for type-aware linting
  {
    languageOptions: {
      parserOptions: {
        projectService: true,
        tsconfigRootDir: import.meta.dirname,
      },
    },
  },
  // React hooks + a11y rules (TS/TSX files)
  {
    files: ['**/*.{ts,tsx}'],
    plugins: {
      'react-hooks': reactHooks,
      'jsx-a11y': jsxA11y,
    },
    rules: {
      ...reactHooks.configs.recommended.rules,
      ...jsxA11y.configs.recommended.rules,
      // Locked decisions
      'react-hooks/exhaustive-deps': 'error',
      '@typescript-eslint/no-unused-vars': ['error', { argsIgnorePattern: '^_' }],
      // Type safety
      '@typescript-eslint/no-floating-promises': 'error',
      '@typescript-eslint/no-misused-promises': [
        'error',
        { checksVoidReturn: { attributes: false } },
      ],
      // Disable React Compiler rules — project does not use React Compiler;
      // these flag legitimate patterns (ref-in-render for stale closure, setState in effects for init)
      'react-hooks/refs': 'off',
      'react-hooks/set-state-in-effect': 'off',
      'react-hooks/immutability': 'off',
    },
  },
  // Disable formatting rules that conflict with Prettier (MUST be last)
  eslintConfigPrettier,
];
