import { describe, expect, it } from 'vitest';
import type { CssTheme } from '$lib/features/profile/queries/cssThemes.svelte';
import {
	buildCssThemePackage,
	cssThemePackageFileName,
	parseCssThemePackage
} from './cssThemePackage';

const theme: CssTheme = {
	id: 'theme-1',
	name: 'House Panels',
	css: ':root { --x: 1px; }',
	revision: 3,
	content_hash: 'a'.repeat(64),
	created_at: 1_700_000_000_000,
	updated_at: 1_700_000_100_000,
	visibility: 'shared',
	disabled: true
};

const packageShape = {
	schema_version: 1,
	id: 'theme-1',
	revision: 3,
	content_hash: 'a'.repeat(64),
	name: 'House Panels',
	css: ':root { --x: 1px; }'
};

describe('CSS theme packages', () => {
	it('builds exactly the six schema-v1 fields and omits visibility and disabled', () => {
		const built = buildCssThemePackage(theme);
		expect(built).toEqual(packageShape);
		expect(Object.keys(built).sort()).toEqual([
			'content_hash',
			'css',
			'id',
			'name',
			'revision',
			'schema_version'
		]);
	});

	it('parses a built package back to the same shape', () => {
		expect(parseCssThemePackage(JSON.stringify(buildCssThemePackage(theme)))).toEqual(packageShape);
	});

	it('ignores unknown extra fields', () => {
		const withExtras = {
			...packageShape,
			description: 'x',
			tags: ['a'],
			author_display: 'someone',
			source: 'test',
			visibility: 'shared',
			disabled: true
		};
		expect(parseCssThemePackage(JSON.stringify(withExtras))).toEqual(packageShape);
	});

	it('refuses malformed JSON and non-objects', () => {
		for (const text of ['{not json', '', '[]', '"theme"', '42', 'null']) {
			expect(() => parseCssThemePackage(text), text).toThrow(
				'That file is not a CSS theme package.'
			);
		}
	});

	it('refuses a missing or wrongly typed required field', () => {
		const missingCss = { ...packageShape } as Record<string, unknown>;
		delete missingCss.css;
		for (const bad of [
			missingCss,
			{ ...packageShape, schema_version: '1' },
			{ ...packageShape, schema_version: 1.5 },
			{ ...packageShape, schema_version: 1e25 },
			{ ...packageShape, id: 7 },
			{ ...packageShape, revision: '3' },
			{ ...packageShape, revision: 1e25 },
			{ ...packageShape, content_hash: null },
			{ ...packageShape, name: ['House Panels'] }
		]) {
			expect(() => parseCssThemePackage(JSON.stringify(bad))).toThrow(/not a CSS theme package/);
		}
	});

	it('makes a safe .json file name from a theme name', () => {
		expect(cssThemePackageFileName('House Panels')).toBe('house-panels.json');
		expect(cssThemePackageFileName('  Café  Night!! ')).toBe('caf-night.json');
		expect(cssThemePackageFileName('../../etc/passwd')).toBe('etc-passwd.json');
		expect(cssThemePackageFileName('   ')).toBe('css-theme.json');
		expect(cssThemePackageFileName('a'.repeat(100) + ' b')).toHaveLength(65);
	});
});
