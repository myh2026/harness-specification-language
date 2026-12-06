// SPDX-FileCopyrightText: 2026 HSL/DHV contributors
// SPDX-License-Identifier: MIT
// ESLint flat 配置 —— 以 Super-Linter v9 的 TEMPLATES/eslint.config.mjs 为基线
// （eslint:recommended + typescript-eslint recommended + eslint-plugin-n flat/recommended
//  + jsonc recommended + prettier 冲突关闭），按本仓库的目录结构收敛作用范围。
import js from '@eslint/js';
import tseslint from 'typescript-eslint';
import n from 'eslint-plugin-n';
import jsonc from 'eslint-plugin-jsonc';
import prettier from 'eslint-config-prettier';

export default [
  {
    ignores: [
      '**/node_modules/**',
      '**/dist/**',
      '**/dist-ide/**',
      '**/.venv/**',
      'ide/dhv-ts/**',
      '**/target/**',
    ],
  },
  js.configs.recommended,
  ...tseslint.configs.recommended,
  n.configs['flat/recommended'],
  ...jsonc.configs['flat/recommended-with-json'],
  {
    files: ['**/*.ts', '**/*.js', '**/*.mjs'],
    languageOptions: {
      ecmaVersion: 2022,
      sourceType: 'module',
      globals: { Bun: 'readonly', console: 'readonly', process: 'readonly', Buffer: 'readonly' },
    },
    rules: {
      // 生成物的围栏注释与类型擦除点大量使用 any / 非空断言（与 tsc strict 并存）
      '@typescript-eslint/no-explicit-any': 'off',
      '@typescript-eslint/no-non-null-assertion': 'off',
      '@typescript-eslint/no-unused-vars': [
        'error',
        { argsIgnorePattern: '^_', varsIgnorePattern: '^_' },
      ],
      // 本仓库是 Bun 工具链，不是 npm 包（n 插件的 node 模块解析规则不适用）
      'n/no-missing-import': 'off',
      'n/no-unpublished-import': 'off',
      'n/no-unsupported-features/es-syntax': 'off',
      'n/no-extraneous-import': 'off',
    },
  },
  {
    files: ['ide/**/*.js', 'tests/**/*.ts', 'toolchain/tests/**/*.ts'],
    rules: { 'n/no-process-exit': 'off' },
  },
  {
    // Bun 工具链的 CLI 入口：`#!/usr/bin/env bun`、process.exit(码)、import.meta.main
    // 都是 Bun 的正式能力（node 兼容规则不适用）
    files: [
      'toolchain/dhv-ts/src/**/*.ts',
      'toolchain/tests/**/*.ts',
      'scripts/**/*.ts',
      'ide/**/*.js',
    ],
    rules: {
      'n/hashbang': 'off',
      'n/no-process-exit': 'off',
      'n/no-unsupported-features/node-builtins': 'off',
      'n/no-unsupported-features/es-syntax': 'off',
    },
  },
  prettier,
];
