import { dirname, posix } from 'node:path';
import ts from 'typescript';

/**
 * Template and HTTP-operation extraction for the contract coverage gates:
 * fresh regexes per call (module-level globals would carry lastIndex state
 * between files), and lexically scoped TypeScript AST analysis for method-level
 * `(METHOD, path)` resolution across `.ts` and `.svelte` files.
 */

/** Templates spelled as string literals in builder calls. */
export function extractV3Templates(source: string): string[] {
	return [...source.matchAll(/\bv3\(\s*['"]([^'"]+)['"]/g)].map((match) => match[1] as string);
}

/** Every builder call, literal or dynamic (dynamic ones fail the gate). */
export function countV3Calls(source: string): number {
	return [...source.matchAll(/\bv3\(/g)].length;
}

export interface ScannedSource {
	/** POSIX path relative to `frontend/src` (e.g. `lib/api/covers.ts`). */
	path: string;
	source: string;
}

interface Sink {
	method: string;
	argIndex: number;
}

interface ImportRef {
	from: string;
	imported: string;
}

interface ParsedFile {
	sf: ts.SourceFile;
	template: string;
	imports: Map<string, ImportRef>;
}

const BUILTIN_SINKS: ReadonlyMap<string, Sink> = new Map([
	['api.v3.GET', { method: 'GET', argIndex: 0 }],
	['api.v3.POST', { method: 'POST', argIndex: 0 }],
	['api.v3.PUT', { method: 'PUT', argIndex: 0 }],
	['api.v3.PATCH', { method: 'PATCH', argIndex: 0 }],
	['api.v3.DELETE', { method: 'DELETE', argIndex: 0 }],
	['api.v3.HEAD', { method: 'HEAD', argIndex: 0 }],
	['api.raw', { method: 'GET', argIndex: 0 }],
	['api.head', { method: 'HEAD', argIndex: 0 }],
	['api.upload', { method: 'POST', argIndex: 0 }],
	['openEventStream', { method: 'GET', argIndex: 0 }],
	['sendJsonBeacon', { method: 'POST', argIndex: 0 }]
]);

const PASSTHROUGH_CALLS = new Set(['withRawQuery', 'getApiUrl', '$derived']);

function splitSvelte(source: string): { script: string; template: string } {
	const scripts: string[] = [];
	const template = source.replace(/<script\b[^>]*>([\s\S]*?)<\/script>/gi, (_, body: string) => {
		scripts.push(body);
		return '';
	});
	return { script: scripts.join('\n;\n'), template };
}

function getCallName(expr: ts.Expression): string | null {
	if (ts.isIdentifier(expr)) return expr.text;
	if (ts.isPropertyAccessExpression(expr)) {
		const left = getCallName(expr.expression);
		return left ? `${left}.${expr.name.text}` : null;
	}
	return null;
}

function enclosingScope(node: ts.Node): ts.Node {
	let cur = node.parent;
	while (cur) {
		if (ts.isSourceFile(cur) || ts.isFunctionLike(cur) || ts.isBlock(cur)) return cur;
		cur = cur.parent;
	}
	return node.getSourceFile();
}

function isExported(node: ts.HasModifiers): boolean {
	return (
		ts.canHaveModifiers(node) &&
		(ts.getModifiers(node)?.some((m) => m.kind === ts.SyntaxKind.ExportKeyword) ?? false)
	);
}

function resolveImport(fromRel: string, spec: string, fileSet: ReadonlySet<string>): string | null {
	let base: string;
	if (spec.startsWith('$lib/')) {
		base = `lib/${spec.slice(5)}`;
	} else if (spec.startsWith('.')) {
		base = posix.normalize(posix.join(dirname(fromRel), spec));
	} else {
		return null;
	}
	for (const candidate of [base, `${base}.ts`, `${base}.svelte`, `${base}/index.ts`]) {
		if (fileSet.has(candidate)) return candidate;
	}
	return null;
}

type ScopeMap = Map<ts.Node, Map<string, Set<string>>>;

function ensureBindingSlot(scopes: ScopeMap, scopeNode: ts.Node, name: string): Set<string> {
	let map = scopes.get(scopeNode);
	if (!map) {
		map = new Map();
		scopes.set(scopeNode, map);
	}
	let set = map.get(name);
	if (!set) {
		set = new Set();
		map.set(name, set);
	}
	return set;
}

function lookupBinding(
	scopes: ScopeMap,
	node: ts.Node,
	name: string
): ReadonlySet<string> | undefined {
	let cur: ts.Node | undefined = node;
	while (cur) {
		const map = scopes.get(cur);
		if (map?.has(name)) return map.get(name);
		cur = cur.parent;
	}
	return undefined;
}

function findBindingScope(scopes: ScopeMap, node: ts.Node, name: string): ts.Node | undefined {
	let cur: ts.Node | undefined = node;
	while (cur) {
		const map = scopes.get(cur);
		if (map?.has(name)) return cur;
		cur = cur.parent;
	}
	return undefined;
}

function addAll(target: Set<string>, values: ReadonlySet<string>): boolean {
	let changed = false;
	for (const value of values) {
		if (!target.has(value)) {
			target.add(value);
			changed = true;
		}
	}
	return changed;
}

function addExport(
	exportsMap: Map<string, Set<string>>,
	name: string,
	values: ReadonlySet<string>
): boolean {
	if (values.size === 0) return false;
	let cur = exportsMap.get(name);
	if (!cur) {
		cur = new Set();
		exportsMap.set(name, cur);
	}
	return addAll(cur, values);
}

/**
 * Resolve every `(METHOD, path)` pair invoked by the given source files,
 * formatted as `"METHOD /api/v3/..."`. Tracks lexically scoped local endpoint
 * bindings, cross-file URL builders, HTTP transport sinks, and browser `src` /
 * `href` loads, while ignoring plain string display of callback paths.
 */
export function extractV3Operations(files: readonly ScannedSource[]): Set<string> {
	const normalized = files.map((file) => ({
		path: file.path.replaceAll('\\', '/'),
		source: file.source
	}));
	const fileSet = new Set(normalized.map((file) => file.path));

	const parsed = new Map<string, ParsedFile>();
	const fileScopes = new Map<string, ScopeMap>();
	const exportedTemplates = new Map<string, Map<string, Set<string>>>();
	const exportedSinks = new Map<string, Map<string, Sink[]>>();
	const localSinks = new Map<string, Map<string, Sink[]>>();

	for (const file of normalized) {
		const isSvelte = file.path.endsWith('.svelte');
		const { script, template } = isSvelte
			? splitSvelte(file.source)
			: { script: file.source, template: '' };
		const sf = ts.createSourceFile(file.path, script, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
		const imports = new Map<string, ImportRef>();

		for (const stmt of sf.statements) {
			if (
				ts.isImportDeclaration(stmt) &&
				ts.isStringLiteral(stmt.moduleSpecifier) &&
				stmt.importClause?.namedBindings &&
				ts.isNamedImports(stmt.importClause.namedBindings)
			) {
				const target = resolveImport(file.path, stmt.moduleSpecifier.text, fileSet);
				if (!target) continue;
				for (const el of stmt.importClause.namedBindings.elements) {
					imports.set(el.name.text, {
						from: target,
						imported: (el.propertyName ?? el.name).text
					});
				}
			}
		}

		const scopes: ScopeMap = new Map();
		const registerDecls = (node: ts.Node) => {
			if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name)) {
				ensureBindingSlot(scopes, enclosingScope(node), node.name.text);
			} else if (ts.isFunctionDeclaration(node) && node.name) {
				ensureBindingSlot(scopes, enclosingScope(node), node.name.text);
			} else if (ts.isParameter(node) && ts.isIdentifier(node.name)) {
				ensureBindingSlot(scopes, node.parent, node.name.text);
			}
			ts.forEachChild(node, registerDecls);
		};
		registerDecls(sf);

		parsed.set(file.path, { sf, template, imports });
		fileScopes.set(file.path, scopes);
		exportedTemplates.set(file.path, new Map());
		exportedSinks.set(file.path, new Map());
		localSinks.set(file.path, new Map());
	}

	function evalExpr(
		node: ts.Node,
		scopes: ScopeMap,
		imports: Map<string, ImportRef>,
		contextNode?: ts.Node
	): Set<string> {
		const out = new Set<string>();
		const walk = (n: ts.Node): void => {
			if (
				ts.isParenthesizedExpression(n) ||
				ts.isAsExpression(n) ||
				ts.isTypeAssertionExpression(n) ||
				ts.isNonNullExpression(n) ||
				ts.isAwaitExpression(n) ||
				ts.isSatisfiesExpression(n)
			) {
				walk(n.expression);
				return;
			}
			if (ts.isConditionalExpression(n)) {
				walk(n.whenTrue);
				walk(n.whenFalse);
				return;
			}
			if (ts.isBinaryExpression(n)) {
				const kind = n.operatorToken.kind;
				if (
					kind === ts.SyntaxKind.BarBarToken ||
					kind === ts.SyntaxKind.QuestionQuestionToken ||
					kind === ts.SyntaxKind.AmpersandAmpersandToken
				) {
					walk(n.left);
					walk(n.right);
				}
				return;
			}
			if (ts.isIdentifier(n)) {
				const bound = lookupBinding(scopes, contextNode ?? n, n.text);
				if (bound) addAll(out, bound);
				return;
			}
			if (ts.isCallExpression(n)) {
				const cname = getCallName(n.expression);
				if (cname === 'v3' && n.arguments.length >= 1 && ts.isStringLiteralLike(n.arguments[0])) {
					out.add(n.arguments[0].text);
					return;
				}
				if (cname && PASSTHROUGH_CALLS.has(cname) && n.arguments.length >= 1) {
					walk(n.arguments[0]);
					return;
				}
				if (ts.isPropertyAccessExpression(n.expression) && n.expression.name.text === 'replace') {
					walk(n.expression.expression);
					return;
				}
				if (ts.isIdentifier(n.expression)) {
					const name = n.expression.text;
					const local = lookupBinding(scopes, contextNode ?? n, name);
					if (local) addAll(out, local);
					const imp = imports.get(name);
					if (imp) {
						const exported = exportedTemplates.get(imp.from)?.get(imp.imported);
						if (exported) addAll(out, exported);
					}
				}
			}
		};
		walk(node);
		return out;
	}

	function collectReturns(
		body: ts.ConciseBody,
		scopes: ScopeMap,
		imports: Map<string, ImportRef>
	): Set<string> {
		if (!ts.isBlock(body)) return evalExpr(body, scopes, imports);
		const out = new Set<string>();
		const visit = (n: ts.Node) => {
			if (ts.isFunctionLike(n)) return;
			if (ts.isReturnStatement(n) && n.expression) {
				addAll(out, evalExpr(n.expression, scopes, imports));
			}
			ts.forEachChild(n, visit);
		};
		ts.forEachChild(body, visit);
		return out;
	}

	// Fixed-point pass over local and exported v3 template bindings.
	for (let pass = 0; pass < 6; pass++) {
		let changed = false;
		for (const file of normalized) {
			const { sf, imports } = parsed.get(file.path)!;
			const scopes = fileScopes.get(file.path)!;
			const exportsMap = exportedTemplates.get(file.path)!;

			const visit = (node: ts.Node) => {
				if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) && node.initializer) {
					const init = node.initializer;
					const vals =
						ts.isArrowFunction(init) || ts.isFunctionExpression(init)
							? collectReturns(init.body, scopes, imports)
							: evalExpr(init, scopes, imports);
					if (addAll(ensureBindingSlot(scopes, enclosingScope(node), node.name.text), vals)) {
						changed = true;
					}
					const stmt = node.parent?.parent;
					if (stmt && ts.isVariableStatement(stmt) && isExported(stmt)) {
						if (addExport(exportsMap, node.name.text, vals)) changed = true;
					}
				} else if (
					ts.isBinaryExpression(node) &&
					node.operatorToken.kind === ts.SyntaxKind.EqualsToken &&
					ts.isIdentifier(node.left)
				) {
					const target = findBindingScope(scopes, node, node.left.text) ?? enclosingScope(node);
					const vals = evalExpr(node.right, scopes, imports);
					if (addAll(ensureBindingSlot(scopes, target, node.left.text), vals)) changed = true;
				} else if (ts.isFunctionDeclaration(node) && node.name && node.body) {
					const vals = collectReturns(node.body, scopes, imports);
					if (addAll(ensureBindingSlot(scopes, enclosingScope(node), node.name.text), vals)) {
						changed = true;
					}
					if (isExported(node) && addExport(exportsMap, node.name.text, vals)) changed = true;
				} else if (ts.isParameter(node) && ts.isIdentifier(node.name) && node.initializer) {
					const vals = evalExpr(node.initializer, scopes, imports);
					if (addAll(ensureBindingSlot(scopes, node.parent, node.name.text), vals)) changed = true;
				}
				ts.forEachChild(node, visit);
			};
			visit(sf);
		}
		if (!changed) break;
	}

	function getSinksForCall(
		filePath: string,
		cname: string,
		imports: Map<string, ImportRef>
	): readonly Sink[] {
		const builtin = BUILTIN_SINKS.get(cname);
		if (builtin) return [builtin];
		const local = localSinks.get(filePath)?.get(cname);
		if (local) return local;
		const imp = imports.get(cname);
		if (imp) return exportedSinks.get(imp.from)?.get(imp.imported) ?? [];
		return [];
	}

	function findForwardedSinks(
		filePath: string,
		params: ts.NodeArray<ts.ParameterDeclaration>,
		body: ts.ConciseBody,
		imports: Map<string, ImportRef>
	): Sink[] {
		const paramNames = params.map((p) => (ts.isIdentifier(p.name) ? p.name.text : null));
		const found: Sink[] = [];
		const seen = new Set<string>();
		const visit = (n: ts.Node) => {
			if (ts.isCallExpression(n)) {
				const cname = getCallName(n.expression);
				if (cname) {
					for (const sink of getSinksForCall(filePath, cname, imports)) {
						const arg = n.arguments[sink.argIndex];
						if (arg && ts.isIdentifier(arg)) {
							const idx = paramNames.indexOf(arg.text);
							const key = `${sink.method}:${idx}`;
							if (idx !== -1 && !seen.has(key)) {
								seen.add(key);
								found.push({ method: sink.method, argIndex: idx });
							}
						}
					}
				}
			}
			ts.forEachChild(n, visit);
		};
		visit(body);
		return found;
	}

	// Fixed-point pass over local and exported HTTP wrapper sinks (e.g. downloadBlob).
	for (let pass = 0; pass < 6; pass++) {
		let changed = false;
		for (const file of normalized) {
			const { sf, imports } = parsed.get(file.path)!;
			const exMap = exportedSinks.get(file.path)!;
			const locMap = localSinks.get(file.path)!;

			for (const stmt of sf.statements) {
				if (ts.isFunctionDeclaration(stmt) && stmt.name && stmt.body) {
					const found = findForwardedSinks(file.path, stmt.parameters, stmt.body, imports);
					if (found.length > (locMap.get(stmt.name.text)?.length ?? 0)) {
						locMap.set(stmt.name.text, found);
						if (isExported(stmt)) exMap.set(stmt.name.text, found);
						changed = true;
					}
				} else if (ts.isVariableStatement(stmt)) {
					for (const decl of stmt.declarationList.declarations) {
						if (
							ts.isIdentifier(decl.name) &&
							decl.initializer &&
							(ts.isArrowFunction(decl.initializer) || ts.isFunctionExpression(decl.initializer))
						) {
							const found = findForwardedSinks(
								file.path,
								decl.initializer.parameters,
								decl.initializer.body,
								imports
							);
							if (found.length > (locMap.get(decl.name.text)?.length ?? 0)) {
								locMap.set(decl.name.text, found);
								if (isExported(stmt)) exMap.set(decl.name.text, found);
								changed = true;
							}
						}
					}
				}
			}
		}
		if (!changed) break;
	}

	const operations = new Set<string>();
	for (const file of normalized) {
		const { sf, template, imports } = parsed.get(file.path)!;
		const scopes = fileScopes.get(file.path)!;

		const visit = (node: ts.Node) => {
			if (ts.isCallExpression(node)) {
				const cname = getCallName(node.expression);
				if (cname) {
					for (const sink of getSinksForCall(file.path, cname, imports)) {
						const arg = node.arguments[sink.argIndex];
						if (arg) {
							for (const tmpl of evalExpr(arg, scopes, imports)) {
								operations.add(`${sink.method} ${tmpl}`);
							}
						}
					}
				}
			} else if (
				ts.isBinaryExpression(node) &&
				node.operatorToken.kind === ts.SyntaxKind.EqualsToken &&
				ts.isPropertyAccessExpression(node.left) &&
				(node.left.name.text === 'src' || node.left.name.text === 'href')
			) {
				for (const tmpl of evalExpr(node.right, scopes, imports)) {
					operations.add(`GET ${tmpl}`);
				}
			}
			ts.forEachChild(node, visit);
		};
		visit(sf);

		if (template) {
			for (const match of template.matchAll(/\b(?:src|href)\s*=\s*\{([^}]+)\}/g)) {
				const exprSf = ts.createSourceFile(
					'template-expr.ts',
					`(${match[1]})`,
					ts.ScriptTarget.Latest,
					true,
					ts.ScriptKind.TS
				);
				const first = exprSf.statements[0];
				if (first && ts.isExpressionStatement(first)) {
					for (const tmpl of evalExpr(first.expression, scopes, imports, sf)) {
						operations.add(`GET ${tmpl}`);
					}
				}
			}
			for (const match of template.matchAll(/\{(src|href)\}/g)) {
				const bound = lookupBinding(scopes, sf, match[1] as string);
				if (bound) {
					for (const tmpl of bound) operations.add(`GET ${tmpl}`);
				}
			}
		}
	}

	return operations;
}
