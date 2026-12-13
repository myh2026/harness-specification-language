// SPDX-FileCopyrightText: 2026 HSL/DHV contributors
// SPDX-License-Identifier: MIT
// 生成物专用的 ESLint flat 配置：与仓库配置同基线（eslint:recommended +
// typescript-eslint recommended + prettier 冲突关闭），但关闭 eslint-plugin-n 的
// node 运行时兼容规则 —— 产物目标是各语言运行时（Bun / Node 由调用方决定），
// 与「本仓库是 Bun 工具链」无关。
import js from '@eslint/js';
import tseslint from 'typescript-eslint';
import prettier from 'eslint-config-prettier';

export default [
  js.configs.recommended,
  ...tseslint.configs.recommended,
  {
    files: ['**/*.ts', '**/*.js'],
    languageOptions: {
      ecmaVersion: 2022,
      sourceType: 'module',
      globals: { console: 'readonly', process: 'readonly', Buffer: 'readonly', Map: 'readonly' },
    },
    rules: {
      '@typescript-eslint/no-explicit-any': 'off',
      '@typescript-eslint/no-non-null-assertion': 'off',
      '@typescript-eslint/no-unused-vars': [
        'error',
        { argsIgnorePattern: '^_', varsIgnorePattern: '^_' },
      ],
    },
  },
  prettier,
];
