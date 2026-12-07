import { readdirSync, readFileSync, statSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { extractV3Operations } from './registryScan';
import { ROUTE_REASONS } from './route-reasons';

/**
 * Every `(METHOD, path)` operation in the OpenAPI document has a caller in the
 * web app or a reason in `route-reasons.ts`. Reasons are stale-checked: an
 * entry fails if the operation was removed from the server or is now called by
 * the web app.
 */

const HTTP_METHODS = new Set(['get', 'post', 'put', 'patch', 'delete', 'head']);

const here = dirname(fileURLToPath(import.meta.url));
const document = JSON.parse(
	readFileSync(join(here, '..', '..', '..', '..', '..', 'server', 'openapi', 'openapi.json'), 'utf8')
) as { paths: Record<string, Record<string, unknown>> };

const documentOps = Object.entries(document.paths).flatMap(([path, methods]) =>
	Object.keys(methods)
		.filter((method) => HTTP_METHODS.has(method.toLowerCase()))
		.map((method) => `${method.toUpperCase()} ${path}`)
);
const documentOpSet = new Set(documentOps);

const srcRoot = join(here, '..', '..', '..');
const scannedFiles = (readdirSync(srcRoot, { recursive: true, encoding: 'utf8' }) as string[])
	.filter((entry) => entry.endsWith('.ts') || entry.endsWith('.svelte'))
	.filter((entry) => !entry.endsWith('.spec.ts') && !entry.endsWith('.test.ts'))
	.filter((entry) => statSync(join(srcRoot, entry)).isFile())
	.map((entry) => ({ path: entry, source: readFileSync(join(srcRoot, entry), 'utf8') }));

const called = extractV3Operations(scannedFiles);
const reasonedOps = ROUTE_REASONS.map((row) => `${row.method.toUpperCase()} ${row.path}`);
const reasonedSet = new Set(reasonedOps);

describe('v3 route coverage', () => {
	it('gives every document operation a web caller or a reason', () => {
		const uncovered = documentOps.filter((op) => !called.has(op) && !reasonedSet.has(op));
		expect(uncovered).toEqual([]);
	});

	it('lists only operations the document has, without duplicates', () => {
		const gone = reasonedOps.filter((op) => !documentOpSet.has(op));
		const duplicates = reasonedOps.filter((op, index) => reasonedOps.indexOf(op) !== index);
		expect(gone).toEqual([]);
		expect(duplicates).toEqual([]);
	});

	it('removes reasons once the web app calls the operation', () => {
		const stale = reasonedOps.filter((op) => called.has(op));
		expect(stale).toEqual([]);
	});
});
