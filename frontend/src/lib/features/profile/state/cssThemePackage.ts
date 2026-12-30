// Pure build/parse helpers for a portable CSS theme package (schema v1):
// one exact snapshot (name and sheet) plus its source id, revision and
// content hash. Export builds a package from a theme the caller owns;
// import parses a chosen file into the same shape and lets the server
// validate the version, hash, name, sheet and limits. No visibility,
// disabled state or owner metadata ever enters a package, and unknown
// extra fields in a file are dropped here.
import type { CssTheme, CssThemePackage } from '$lib/features/profile/queries/cssThemes.svelte';

/** Maximum package file size read from disk before parsing (256 KiB). */
export const MAX_CSS_THEME_PACKAGE_BYTES = 256 * 1024;

/** The package a theme exports as: exactly the six schema-v1 fields. */
export function buildCssThemePackage(theme: CssTheme): CssThemePackage {
	return {
		schema_version: 1,
		id: theme.id,
		revision: theme.revision,
		content_hash: theme.content_hash,
		name: theme.name,
		css: theme.css
	};
}

/** A safe download name for a theme package: the theme name slugified, plus `.json`. */
export function cssThemePackageFileName(name: string): string {
	const slug = name
		.trim()
		.toLowerCase()
		.replace(/[^a-z0-9]+/g, '-')
		.replace(/^-+|-+$/g, '')
		.slice(0, 60)
		.replace(/-+$/, '');
	return `${slug || 'css-theme'}.json`;
}

function packageFieldError(field: string): Error {
	return new Error(
		`That file is not a CSS theme package: "${field}" is missing or has the wrong type.`
	);
}

/**
 * Parse a chosen package file: JSON, an object, and the six required
 * fields with the right types. Extra fields are ignored. Anything beyond
 * shape - schema version, hash, name and sheet rules - is the server's
 * call, so a package that parses here can still be refused on import.
 * Throws an Error worded for the screen.
 */
export function parseCssThemePackage(text: string): CssThemePackage {
	let parsed: unknown;
	try {
		parsed = JSON.parse(text);
	} catch {
		throw new Error('That file is not a CSS theme package.');
	}
	if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
		throw new Error('That file is not a CSS theme package.');
	}
	const record = parsed as Record<string, unknown>;
	const integer = (field: string): number => {
		const value = record[field];
		if (typeof value !== 'number' || !Number.isSafeInteger(value)) throw packageFieldError(field);
		return value;
	};
	const string = (field: string): string => {
		const value = record[field];
		if (typeof value !== 'string') throw packageFieldError(field);
		return value;
	};
	return {
		schema_version: integer('schema_version'),
		id: string('id'),
		revision: integer('revision'),
		content_hash: string('content_hash'),
		name: string('name'),
		css: string('css')
	};
}
