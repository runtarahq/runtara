import prettier from 'eslint-config-prettier';
import path from 'node:path';
import js from '@eslint/js';
import { plugin as shadcn } from '@shadcn/lint';
import svelte from 'eslint-plugin-svelte';
import { defineConfig, includeIgnoreFile } from 'eslint/config';
import globals from 'globals';
import ts from 'typescript-eslint';

const gitignorePath = path.resolve(import.meta.dirname, '.gitignore');

export default defineConfig(
	includeIgnoreFile(gitignorePath),
	// Files served as they are (static/config.js) and generated OpenAPI clients, not hand-written code.
	{ ignores: ['static/**', 'src/lib/api/generated/**', 'scripts/**', 'docker/**', 'e2e-live/**'] },
	js.configs.recommended,
	ts.configs.recommendedTypeChecked,
	svelte.configs.recommended,
	prettier,
	svelte.configs.prettier,
	{
		languageOptions: {
			parserOptions: { projectService: true },
			globals: { ...globals.browser, ...globals.node }
		},
		rules: {
			// typescript-eslint strongly recommend that you do not use the no-undef lint rule on TypeScript projects.
			// see: https://typescript-eslint.io/troubleshooting/faqs/eslint/#i-get-errors-from-the-no-undef-rule-about-global-variables-not-being-defined-even-though-there-are-no-typescript-errors
			'no-undef': 'off'
		}
	},
	{
		files: ['**/*.svelte', '**/*.svelte.ts', '**/*.svelte.js'],
		languageOptions: {
			parserOptions: {
				projectService: true,
				extraFileExtensions: ['.svelte'],
				parser: ts.parser
			}
		}
	},
	{
		plugins: { shadcn },
		settings: {
			shadcn: {
				ui: '#lib/ui'
			}
		},
		rules: {
			'shadcn/no-restyle': ['error', { allow: ['layout'] }],
			'shadcn/no-raw-colors': 'error',
			'shadcn/no-arbitrary-values': 'error',
			'shadcn/no-inline-styles': 'error',
			'shadcn/no-unknown-classes': [
				'error',
				{
					// @xyflow/svelte interaction hooks and classes styled in studio-canvas.css.
					allow: [
						'nopan',
						'nodrag',
						'nowheel',
						'studio-flow',
						'studio-container-header',
						'studio-node-dimmed',
						'studio-node-run-faded',
						'studio-slot-handle-anchor',
						'studio-slot-lane',
						'studio-slot-interactive',
						'studio-edge-ink',
						'studio-edge-faded',
						'studio-edge-error',
						'studio-edge-dashed',
						'studio-edge-default',
						'studio-dataflow-edge',
						'studio-dataflow-up',
						'studio-dataflow-down',
						'studio-dataflow-state',
						'studio-dataflow-transitive',
						'studio-dataflow-dim',
						'studio-split-panes',
						'studio-split-handle',
						'studio-inspector-dock',
						'studio-context-menu',
						'svelte-flow__edge-path'
					]
				}
			],
			'shadcn/require-static-classes': 'error'
		}
	},
	{
		files: ['src/lib/ui/**'],
		rules: {
			'shadcn/no-restyle': 'off'
		}
	},
	{
		rules: {
			// The console is served at the root path (no paths.base) on both Docker and
			// Cloudflare, and internal links are built by the route helpers in
			// src/lib/app/app.svelte.ts, so links and goto() need no resolve().
			'svelte/no-navigation-without-resolve': ['error', { ignoreLinks: true, ignoreGoto: true }]
		}
	}
);
