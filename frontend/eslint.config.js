import prettier from 'eslint-config-prettier';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { includeIgnoreFile } from '@eslint/compat';
import js from '@eslint/js';
import svelte from 'eslint-plugin-svelte';
import { defineConfig } from 'eslint/config';
import globals from 'globals';
import ts from 'typescript-eslint';
import svelteConfig from './svelte.config.js';

const gitignorePath = fileURLToPath(new URL('./.gitignore', import.meta.url));

// Writes to the query cache must go through the persister helpers.
const queryClientRules = [
	// Ensure not to call setQueriesData or setQueryData on any client directly, whatever the variable is called, as this will bypass the persister and lead to data loss on page refresh.
	{
		selector: "CallExpression[callee.property.name='setQueriesData']",
		message:
			"Direct use of 'setQueriesData' is forbidden. Please use 'setQueryDataWithPersister' per matching query key instead (no plural helper exists)."
	},
	{
		selector: "CallExpression[callee.property.name='setQueryData']",
		message:
			"Direct use of 'setQueryData' is forbidden. Please use the 'setQueryDataWithPersister' function instead."
	},
	{
		selector: "CallExpression[callee.property.name='invalidateQueries']",
		message:
			"Direct use of 'invalidateQueries' is forbidden. Please use the custom 'invalidateQueriesWithPersister' hook instead."
	}
];

// A mutation hook exported from a queries folder is create<Action>Mutation. Matches
// an exported function that returns a call to any *Mutation builder, and one
// taken from a settings section's save.
const MUTATION_HOOK_NAME = '/^create[A-Z]\\w*Mutation$/';
const MUTATION_BUILDER = '/Mutation$/';
const mutationNameMessage = 'A mutation hook is named create<Action>Mutation.';
const mutationNameRules = [
	{
		selector: `ExportNamedDeclaration VariableDeclarator[id.name!=${MUTATION_HOOK_NAME}] > ArrowFunctionExpression > CallExpression[callee.name=${MUTATION_BUILDER}]`,
		message: mutationNameMessage
	},
	{
		selector: `ExportNamedDeclaration VariableDeclarator[id.name!=${MUTATION_HOOK_NAME}] > ArrowFunctionExpression > BlockStatement > ReturnStatement > CallExpression[callee.name=${MUTATION_BUILDER}]`,
		message: mutationNameMessage
	},
	{
		selector: `ExportNamedDeclaration > FunctionDeclaration[id.name!=${MUTATION_HOOK_NAME}] > BlockStatement > ReturnStatement > CallExpression[callee.name=${MUTATION_BUILDER}]`,
		message: mutationNameMessage
	},
	{
		selector: `ExportNamedDeclaration VariableDeclarator[id.name!=${MUTATION_HOOK_NAME}] > MemberExpression[property.name='save']`,
		message: mutationNameMessage
	}
];

// Server calls go through the transport in src/lib/api/: URLs come from v3()
// registry templates, requests from the api client. An API path literal or a
// raw fetch anywhere else skips the contract check, so both are errors outside
// the transport. A path literal is allowed only as the template argument of
// v3() and as a type argument naming a contract path. Module specifiers such
// as '$lib/api/client' are not paths and do not match; a full URL to a
// versioned API path ('https://host/api/v3/...') does, and so does a bare
// base such as '/api/v1' with nothing after it, while third-party links such
// as 'https://www.last.fm/api/account' do not. Event streams, beacons and XHR
// are server channels too, so they stay in the transport as well.
const API_PATH = '/(^|[^\\w$.]|:\\/\\/[^/]*)\\/api\\/v\\d+(?=\\/|$)/';
const transportRules = [
	{
		selector: `Literal[value=${API_PATH}]:not(CallExpression[callee.name='v3'] > Literal.arguments):not(TSLiteralType > Literal)`,
		message:
			'API paths belong in a v3() registry template, or on the waiting-on-backend list in eslint.config.js.'
	},
	{
		selector: `TemplateElement[value.raw=${API_PATH}]`,
		message:
			'API paths belong in a v3() registry template, or on the waiting-on-backend list in eslint.config.js.'
	},
	{
		// static attribute values in Svelte markup (href="/api/...")
		selector: `SvelteLiteral[value=${API_PATH}]`,
		message:
			'API paths belong in a v3() registry template, or on the waiting-on-backend list in eslint.config.js.'
	},
	{
		// fetch by any route: called, aliased, destructured or passed along
		selector:
			"Identifier[name='fetch']:not(MemberExpression[computed=false] > Identifier.property):not(Property > Identifier.key):not(TSPropertySignature > Identifier.key):not(MethodDefinition > Identifier.key)",
		message: 'Use the api client from $lib/api/client instead of fetch.'
	},
	{
		// window.fetch, globalThis.fetch, a load event's event.fetch
		selector: "MemberExpression[computed=false][property.name='fetch']",
		message: 'Use the api client from $lib/api/client instead of fetch.'
	},
	{
		selector: 'NewExpression[callee.name=/^(EventSource|XMLHttpRequest)$/]',
		message: 'Open server channels through $lib/api (openEventStream) instead.'
	},
	{
		selector: "MemberExpression[computed=false][property.name='sendBeacon']",
		message: 'Send beacons through $lib/api/channels (sendJsonBeacon) instead.'
	}
];

// The page's content-security policy (server/src/security_headers.rs) refuses
// a style attribute written into markup, so a static style="..." on an element
// is refused in every browser while vite dev and the specs, which send no
// policy, show nothing. A style attribute with an expression in it, style={x}
// and style: directives are set through the style object, which the policy
// does not govern, and stay allowed. eslint-plugin-svelte 3.23.0's
// svelte/no-inline-styles cannot tell the two apart (its one option is
// allowTransitions), hence a selector.
const markupRules = [
	{
		selector:
			"SvelteElement[kind='html'] > SvelteStartTag > SvelteAttribute[key.name='style'][value.length=1][value.0.type='SvelteLiteral']",
		message:
			'The content-security policy refuses a static style attribute. Use a class, or style: directives.'
	}
];

// Retired ways of doing things the app now does in one place. The browser's
// confirm() blocks the page and cannot be styled; ConfirmDialog asks instead.
const retiredRules = [
	{
		selector: "Identifier[name='createLocalStorageCache']",
		message: 'Queries are saved to the browser only through their meta.persist.'
	},
	{
		selector:
			"CallExpression[callee.name='confirm'], CallExpression[callee.object.name=/^(window|globalThis|self)$/][callee.property.name='confirm']",
		message: 'Ask with ConfirmDialog from $lib/ui, not the browser confirm().'
	}
];

// TanStack Query tracking is wired through watchAnswers() in lib/queries/watchAnswers.ts.
// Setting notifyOnChangeProps bypasses that tracking or triggers full re-renders on background refreshes.
const notifyOnChangePropsRules = [
	{
		selector: "Property[key.name='notifyOnChangeProps'], Property[key.value='notifyOnChangeProps']",
		message: 'Never set notifyOnChangeProps; query tracking is handled by watchAnswers().'
	}
];

// Uniform 1px borders all round: never draw coloured or thick left-edge accent bars.
const BORDER_LEFT_ACCENT =
	'/(^|\\s)([^\\s:]+:)*border-l-([248]|primary|secondary|accent|warning|error|info|success|\\[)/';
const BORDER_LEFT_ACCENT_MESSAGE =
	'Never use coloured or thick left-edge accent bars; use uniform 1px borders all round.';
const borderAccentRules = [
	{
		selector: `SvelteAttribute[key.name='class'] > SvelteLiteral[value=${BORDER_LEFT_ACCENT}]`,
		message: BORDER_LEFT_ACCENT_MESSAGE
	},
	{
		selector:
			"SvelteDirective[kind='Class'][key.name.name=/^border-l-([248]|primary|secondary|accent|warning|error|info|success|\\[)/]",
		message: BORDER_LEFT_ACCENT_MESSAGE
	},
	{
		selector: `Literal[value=${BORDER_LEFT_ACCENT}]`,
		message: BORDER_LEFT_ACCENT_MESSAGE
	},
	{
		selector: `TemplateElement[value.raw=${BORDER_LEFT_ACCENT}]`,
		message: BORDER_LEFT_ACCENT_MESSAGE
	}
];

// Strict CSP forbids dynamic code evaluation and raw DOM markup sinks.
// Markup from strings goes only through SafeHtml.svelte (sanitized via DOMPurify).
const CSP_EVAL_MESSAGE = 'Strict CSP forbids eval() and dynamic Function constructors.';
const CSP_DOM_MESSAGE =
	'Never write raw HTML to the DOM or call document.write(); render sanitized markup through SafeHtml from $lib/ui.';
const cspSinkRules = [
	{
		selector:
			"CallExpression[callee.name='eval'], MemberExpression[computed=false][property.name='eval']",
		message: CSP_EVAL_MESSAGE
	},
	{
		selector: "NewExpression[callee.name='Function'], CallExpression[callee.name='Function']",
		message: CSP_EVAL_MESSAGE
	},
	{
		selector:
			'MemberExpression[computed=false][property.name=/^(innerHTML|outerHTML|insertAdjacentHTML)$/], MemberExpression[computed=true][property.value=/^(innerHTML|outerHTML|insertAdjacentHTML)$/]',
		message: CSP_DOM_MESSAGE
	},
	{
		selector:
			"MemberExpression[computed=false][object.name='document'][property.name=/^(write|writeln)$/], MemberExpression[computed=false][object.property.name=/^(document|contentDocument)$/][property.name=/^(write|writeln)$/]",
		message: CSP_DOM_MESSAGE
	}
];

// Query keys must go through lib/queries/keys.ts factories so user scope is never omitted.
const rawQueryKeyRules = [
	{
		selector:
			"Property[key.name='queryKey'] > ArrayExpression.value, Property[key.name='queryKey'] > TSAsExpression.value > ArrayExpression",
		message:
			'Build queryKey via a key factory using key() from $lib/queries/keys instead of an inline array literal.'
	}
];

// Every queryFn calling the typed api client must bind AbortSignal from TanStack Query's context
// so cancelled or superseded queries abort in-flight HTTP requests.
const API_CALL =
	":matches(CallExpression[callee.object.name='api'], CallExpression[callee.object.object.name='api'])";
const QUERY_FN_TARGETS = [
	"Property[key.name='queryFn'] > :matches(ArrowFunctionExpression, FunctionExpression)",
	"Property[key.name='queryFn'] > ConditionalExpression > :matches(ArrowFunctionExpression, FunctionExpression)"
];
const ABORT_SIGNAL_MESSAGE =
	'Bind `signal` from the queryFn context and forward it to api.* calls.';
const abortSignalRules = QUERY_FN_TARGETS.flatMap((target) => [
	{
		// () => api.v3.GET(...)
		selector: `${target}[params.length=0]:has(${API_CALL})`,
		message: ABORT_SIGNAL_MESSAGE
	},
	{
		// ({ pageParam }) => api.v3.GET(...)
		selector: `${target}:has(${API_CALL}) > ObjectPattern.params:first-child:not(:has(Property[key.name='signal']))`,
		message: ABORT_SIGNAL_MESSAGE
	},
	{
		// ({ pageParam } = {}) => api.v3.GET(...)
		selector: `${target}:has(${API_CALL}) > AssignmentPattern.params:first-child > ObjectPattern.left:not(:has(Property[key.name='signal']))`,
		message: ABORT_SIGNAL_MESSAGE
	},
	{
		// ({ signal: _signal }) => api.v3.GET(...)
		selector: `${target}:has(${API_CALL}) > ObjectPattern.params:first-child > Property[key.name='signal'][value.name=/^_/]`,
		message: ABORT_SIGNAL_MESSAGE
	},
	{
		// ({ signal: _signal } = {}) => api.v3.GET(...)
		selector: `${target}:has(${API_CALL}) > AssignmentPattern.params:first-child > ObjectPattern.left > Property[key.name='signal'][value.name=/^_/]`,
		message: ABORT_SIGNAL_MESSAGE
	},
	{
		// (ctx) => api.v3.GET(...) without reading ctx.signal
		selector: `${target}[params.0.type='Identifier']:not(:has(MemberExpression[property.name='signal'])):has(${API_CALL})`,
		message: ABORT_SIGNAL_MESSAGE
	}
]);

// Per-user browser choices go through createUserChoice ($lib/stores/userChoice.svelte.ts)
// so storage access stays account-isolated and resilient to unavailable storage.
const localStorageRules = [
	{
		selector:
			"Identifier[name='localStorage']:not(Property[computed=false] > Identifier.key):not(TSPropertySignature > Identifier.key):not(MethodDefinition > Identifier.key)",
		message:
			'Use createUserChoice from $lib/stores/userChoice.svelte for per-user browser choices instead of localStorage.'
	}
];

// Buttons, cards and text inputs come from the kit in src/lib/ui, so their
// look is defined in one place. Outside the kit a DaisyUI btn or card class
// (bare or with one of its modifiers) is refused wherever a class can come
// from: a class attribute, a class: directive, or a string or template
// literal. Only whole class tokens match, optionally behind variant prefixes
// such as md:, so names like crate-card, tab-btn or group/card do not.
const BTN_CLASS =
	'btn(-(xs|sm|md|lg|xl|primary|secondary|accent|neutral|ghost|outline|link|error|warning|success|info|circle|square|wide|block|active|soft|dash))?';
const CARD_CLASS = 'card(-(body|title|actions|xs|sm|md|lg|xl|side|border|dash))?';
const kitClassRules = (name, message) => {
	const token = `/(^|\\s)([^\\s:]+:)*${name}(\\s|$)/`;
	return [
		{ selector: `SvelteAttribute[key.name='class'] > SvelteLiteral[value=${token}]`, message },
		{ selector: `SvelteDirective[kind='Class'][key.name.name=/^${name}$/]`, message },
		{ selector: `Literal[value=${token}]`, message },
		{ selector: `TemplateElement[value.raw=${token}]`, message }
	];
};
// Checkboxes, radios, ranges, file inputs, selects and textareas stay plain.
const TEXT_INPUT_TYPE = '/^(text|search|url|email|password|number|date|time|tel)$/';
const TEXT_INPUT_MESSAGE =
	'Text inputs come from the kit: use Input, or TextField, NumberField or SecretField for a labelled row, from $lib/ui.';
const INPUT_TAG = "SvelteElement[kind='html'][name.name='input'] > SvelteStartTag";
// Modal (and ConfirmDialog on top of it) owns showModal, Escape, the backdrop
// and handing focus back, so a <dialog> element is written only there.
const dialogRule = {
	selector: "SvelteElement[kind='html'][name.name='dialog']",
	message: 'Dialogs come from the kit: use Modal or ConfirmDialog from $lib/ui.'
};
const kitRules = [
	...kitClassRules(
		BTN_CLASS,
		'Buttons come from the kit: use Button, IconButton or AsyncButton from $lib/ui.'
	),
	...kitClassRules(
		CARD_CLASS,
		'Cards come from the kit: use Card from $lib/ui, with its title, header and actions.'
	),
	{
		selector: `${INPUT_TAG}:not(:has(SvelteAttribute[key.name='type']))`,
		message: TEXT_INPUT_MESSAGE
	},
	{
		// type="text", or type={...} that can evaluate to a text-like type
		selector: `${INPUT_TAG} > SvelteAttribute[key.name='type'] :matches(SvelteLiteral, Literal)[value=${TEXT_INPUT_TYPE}]`,
		message: TEXT_INPUT_MESSAGE
	},
	dialogRule
];

// In-app links and goto take their path through withBasePath
// (lib/utils/basePath.ts), so a deployment base path is kept. A root path
// written as a literal skips it: an href (static, in {...} or a template
// literal) or the first argument of goto.
const ROOT_PATH = '/^\\/(?!\\/)/';
const LINK_MESSAGE = 'Wrap an in-app path in withBasePath from $lib/utils/basePath.';
const linkRules = [
	{
		selector: `SvelteAttribute[key.name='href'] > SvelteLiteral[value=${ROOT_PATH}]`,
		message: LINK_MESSAGE
	},
	{
		selector: `SvelteAttribute[key.name='href'] > SvelteMustacheTag > Literal[value=${ROOT_PATH}]`,
		message: LINK_MESSAGE
	},
	{
		selector: `SvelteAttribute[key.name='href'] > SvelteMustacheTag > TemplateLiteral[quasis.0.value.raw=${ROOT_PATH}]`,
		message: LINK_MESSAGE
	},
	{
		selector: `CallExpression[callee.name='goto'] > Literal.arguments:first-child[value=${ROOT_PATH}]`,
		message: LINK_MESSAGE
	},
	{
		selector: `CallExpression[callee.name='goto'] > TemplateLiteral.arguments:first-child[quasis.0.value.raw=${ROOT_PATH}]`,
		message: LINK_MESSAGE
	},
	// A link into Settings or a Profile row comes from the list of where
	// settings live (features/settings/state/settingsPages.ts), so it moves
	// with its block.
	...['Literal[value', 'TemplateElement[value.raw', 'SvelteLiteral[value'].flatMap((node) => [
		{
			selector: `${node}=/\\/settings\\?tab=/]`,
			message: 'Link into Settings with settingsHref or settingsPageHref from settingsPages.ts.'
		},
		{
			selector: `${node}=/\\/profile#/]`,
			message: 'Link into Profile with profileHref or profilePath from settingsPages.ts.'
		}
	])
];

// A feature in src/lib/features/<name> keeps its components, queries and state
// to itself. Another feature imports only the modules on that feature's public
// list in src/lib/features/public.json, and the list names every feature. A
// stylesheet exports nothing, so it is imported where it lives. The rule has
// its own name, so the no-restricted-imports block for components below still
// applies.
const PUBLIC = JSON.parse(
	readFileSync(new URL('./src/lib/features/public.json', import.meta.url), 'utf8')
);
const FEATURES = Object.keys(PUBLIC);
const BOUNDARY_MESSAGE =
	'Import another feature only through a $lib path on its public list in src/lib/features/public.json.';
const escapeRegex = (text) => text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
// An import names a .ts or .js module without its extension, so both spellings pass.
const publicSpecifiers = (name) =>
	FEATURES.filter((other) => other !== name).flatMap((other) =>
		PUBLIC[other].map((path) => escapeRegex(`${other}/${path}`).replace(/\\\.(ts|js)$/, '(\\.$1)?'))
	);
const featureBoundary = (name) => {
	const open = publicSpecifiers(name);
	const allowed = open.length ? `(?!(?:${open.join('|')})$)` : '';
	return {
		files: [`src/lib/features/${name}/**`],
		rules: {
			'@typescript-eslint/no-restricted-imports': [
				'error',
				{
					patterns: [
						{
							regex: `^\\$lib/features/(?!${name}/)${allowed}(?!.*\\.css$)`,
							message: BOUNDARY_MESSAGE
						},
						{
							// a relative path that climbs into another feature
							regex: `^(\\.\\./)+(features/)?(${FEATURES.filter((other) => other !== name).join('|')})/(?!.*\\.css$)`,
							message: BOUNDARY_MESSAGE
						}
					]
				}
			]
		}
	};
};

// The transport itself: the api client and the page-scoped fetch it wraps.
const TRANSPORT = ['src/lib/api/**', 'src/lib/utils/navigationAbort.ts'];

// Verified infrastructure allowlists for the CSP, query-key, and localStorage rules.
const CSP_ALLOWLIST = ['src/lib/ui/SafeHtml.svelte', 'src/lib/features/cards/frame/sdk.ts'];
const QUERY_KEY_ALLOWLIST = ['src/lib/queries/keys.ts', 'src/lib/queries/featureKeys.ts'];
const LOCAL_STORAGE_GENERAL_ALLOWLIST = [
	'src/lib/stores/userChoice.svelte.ts',
	'src/lib/stores/theme.svelte.ts',
	'src/lib/stores/sidebar.svelte.ts',
	'src/lib/utils/userSessionCleanup.ts',
	'src/routes/+layout.ts',
	'src/lib/features/player/state/storedSession.ts',
	'src/lib/features/player/state/queueSync.svelte.ts',
	'src/lib/features/player/state/eq.svelte.ts',
	'src/lib/features/player/state/playerUtils.ts',
	'src/lib/features/discover/state/deckSampler.svelte.ts',
	'src/lib/features/library/state/rememberedFilters.svelte.ts',
	'src/lib/features/profile/state/appearance.svelte.ts'
];
const LOCAL_STORAGE_QUERY_ALLOWLIST = [
	'src/lib/queries/events/MuxEventStream.ts',
	'src/lib/queries/musicbrainz/sourceScope.svelte.ts'
];
const LOCAL_STORAGE_SVELTE_ALLOWLIST = [
	'src/lib/features/playlists/components/PlaylistExportModal.svelte'
];

// Error toasts in catch blocks, .catch() / .then(..., onRejected) callbacks,
// and mutation onError handlers must go through toastStore.fromError(error, fallback)
// (or createAppMutation({ errorFallback })) so 5xx errorRef codes, safe 5xx and
// provider outage notices, and SessionExpiredError suppression are never dropped.
const ERROR_TOAST_MESSAGE =
	'Use toastStore.fromError(error, fallback) or createAppMutation({ errorFallback }) instead of toastStore.show/notify with type "error" in catch or onError handlers.';
const ERROR_TOAST_SHOW_DIRECT =
	"CallExpression[callee.object.name='toastStore'][callee.property.name='show'] > ObjectExpression.arguments:first-child > Property[key.name='type'] Literal[value='error']";
const ERROR_TOAST_SHOW_COND =
	"CallExpression[callee.object.name='toastStore'][callee.property.name='show'] > ConditionalExpression.arguments:first-child > ObjectExpression > Property[key.name='type'] Literal[value='error']";
const ERROR_TOAST_NOTIFY_DIRECT =
	"CallExpression[callee.object.name='toastStore'][callee.property.name='notify'] > Literal.arguments:nth-child(2)[value='error']";
const ERROR_TOAST_NOTIFY_EXPR =
	"CallExpression[callee.object.name='toastStore'][callee.property.name='notify'] > .arguments:nth-child(2) Literal[value='error']";
const errorToastRules = [
	'CatchClause',
	"Property[key.name='onError']",
	"CallExpression[callee.property.name='catch'] > .arguments:first-child",
	"CallExpression[callee.property.name='then'] > .arguments:nth-child(2)"
].flatMap((scope) => [
	{ selector: `${scope} ${ERROR_TOAST_SHOW_DIRECT}`, message: ERROR_TOAST_MESSAGE },
	{ selector: `${scope} ${ERROR_TOAST_SHOW_COND}`, message: ERROR_TOAST_MESSAGE },
	{ selector: `${scope} ${ERROR_TOAST_NOTIFY_DIRECT}`, message: ERROR_TOAST_MESSAGE },
	{ selector: `${scope} ${ERROR_TOAST_NOTIFY_EXPR}`, message: ERROR_TOAST_MESSAGE }
]);

// Opacity-dimmed text fails WCAG AA contrast across themes; use text-muted or text-base-content.
const OPACITY_TEXT = '/\\btext-(base-content|muted|title|ink)\\/\\d+\\b/';
const OPACITY_TEXT_MESSAGE =
	'Never dim text with opacity modifiers (text-base-content/N, text-muted/N, text-title/N, text-ink/N); use text-muted or text-base-content.';
const opacityTextRules = [
	{
		selector: `SvelteAttribute[key.name='class'] > SvelteLiteral[value=${OPACITY_TEXT}]`,
		message: OPACITY_TEXT_MESSAGE
	},
	{
		selector: `Literal[value=${OPACITY_TEXT}]`,
		message: OPACITY_TEXT_MESSAGE
	},
	{
		selector: `TemplateElement[value.raw=${OPACITY_TEXT}]`,
		message: OPACITY_TEXT_MESSAGE
	}
];

// Raw hex colours bypass the 3-theme token system in theme.css.
const RAW_HEX_COLOR =
	'/(text|bg|border|fill|stroke)-\\[#[0-9a-fA-F]{3,8}\\]|(color|background(-color)?|border(-color)?)\\s*:\\s*#[0-9a-fA-F]{3,8}/';
const RAW_HEX_COLOR_MESSAGE =
	'Never hardcode raw hex colours in components; use theme tokens from theme.css.';
const rawHexColorRules = [
	{
		selector: `SvelteLiteral[value=${RAW_HEX_COLOR}]`,
		message: RAW_HEX_COLOR_MESSAGE
	},
	{
		selector: `SvelteText[value=${RAW_HEX_COLOR}]`,
		message: RAW_HEX_COLOR_MESSAGE
	},
	{
		selector: `Literal[value=${RAW_HEX_COLOR}]`,
		message: RAW_HEX_COLOR_MESSAGE
	},
	{
		selector: `TemplateElement[value.raw=${RAW_HEX_COLOR}]`,
		message: RAW_HEX_COLOR_MESSAGE
	}
];

// UI copy uses plain hyphens (-), never U+2014 em-dashes.
const EM_DASH = '/\\u2014/';
const EM_DASH_MESSAGE = 'Use a plain hyphen (-), never an em-dash (U+2014), in UI copy.';
const emDashRules = [
	{
		selector: `SvelteText[value=${EM_DASH}]`,
		message: EM_DASH_MESSAGE
	},
	{
		selector: `SvelteLiteral[value=${EM_DASH}]`,
		message: EM_DASH_MESSAGE
	},
	{
		selector: `Literal[value=${EM_DASH}]`,
		message: EM_DASH_MESSAGE
	},
	{
		selector: `TemplateElement[value.raw=${EM_DASH}]`,
		message: EM_DASH_MESSAGE
	}
];

// Shared production syntax rules applied across non-spec src/**/*.{ts,js,svelte}.
const srcBaseSyntax = [
	...queryClientRules,
	...transportRules,
	...markupRules,
	...retiredRules,
	...linkRules,
	...notifyOnChangePropsRules,
	...borderAccentRules,
	...opacityTextRules,
	...rawHexColorRules,
	...emDashRules,
	...errorToastRules
];

// Compose a flat-config no-restricted-syntax list without dropping shared rules.
function srcSyntax({ csp = true, rawQueryKey = true, localStorage = true, extra = [] } = {}) {
	return [
		'error',
		...srcBaseSyntax,
		...(csp ? cspSinkRules : []),
		...(rawQueryKey ? rawQueryKeyRules : []),
		...(localStorage ? localStorageRules : []),
		...extra
	];
}

export default defineConfig(
	includeIgnoreFile(gitignorePath),
	js.configs.recommended,
	...ts.configs.recommended,
	...svelte.configs.recommended,
	prettier,
	...svelte.configs.prettier,
	{
		languageOptions: {
			globals: { ...globals.browser, ...globals.node }
		},
		rules: {
			// typescript-eslint strongly recommend that you do not use the no-undef lint rule on TypeScript projects.
			// see: https://typescript-eslint.io/troubleshooting/faqs/eslint/#i-get-errors-from-the-no-undef-rule-about-global-variables-not-being-defined-even-though-there-are-no-typescript-errors
			'no-undef': 'off',
			// In-app paths go through withBasePath, which linkRules checks.
			'svelte/no-navigation-without-resolve': 'off',
			'@typescript-eslint/no-explicit-any': 'error',
			'@typescript-eslint/no-unused-vars': [
				'error',
				{ argsIgnorePattern: '^_', varsIgnorePattern: '^_', caughtErrorsIgnorePattern: '^_' }
			]
		}
	},
	{
		files: ['**/*.svelte', '**/*.svelte.ts', '**/*.svelte.js'],
		languageOptions: {
			parserOptions: {
				projectService: true,
				extraFileExtensions: ['.svelte'],
				parser: ts.parser,
				svelteConfig
			}
		}
	},
	{
		rules: {
			'no-restricted-syntax': ['error', ...queryClientRules, ...markupRules, ...retiredRules]
		}
	},
	{
		// A spec's fake client may call these.
		files: ['src/**/*.spec.ts'],
		rules: {
			'no-restricted-syntax': ['error', ...markupRules, ...retiredRules]
		}
	},
	{
		// The one component allowed to render a string as markup: it sanitizes
		// first. Everywhere else svelte/no-at-html-tags stays an error.
		files: ['src/lib/ui/SafeHtml.svelte'],
		rules: {
			'svelte/no-at-html-tags': 'off'
		}
	},
	{
		files: ['src/**/*.ts', 'src/**/*.js', 'src/**/*.svelte'],
		ignores: [...TRANSPORT, 'src/**/*.spec.ts', 'src/**/*.test.ts', 'src/**/*.d.ts'],
		rules: {
			'no-restricted-syntax': srcSyntax()
		}
	},
	{
		files: ['src/lib/queries/**/*.ts', 'src/lib/features/*/queries/**/*.ts'],
		ignores: ['src/**/*.spec.ts', 'src/**/*.test.ts'],
		rules: {
			'no-restricted-syntax': srcSyntax({
				extra: [...mutationNameRules, ...abortSignalRules]
			})
		}
	},
	{
		files: ['src/**/*.svelte'],
		ignores: [...TRANSPORT, 'src/lib/ui/**'],
		rules: {
			'no-restricted-syntax': srcSyntax({ extra: kitRules })
		}
	},
	{
		files: CSP_ALLOWLIST,
		rules: {
			'no-restricted-syntax': srcSyntax({ csp: false })
		}
	},
	{
		files: QUERY_KEY_ALLOWLIST,
		rules: {
			'no-restricted-syntax': srcSyntax({
				rawQueryKey: false,
				extra: [...mutationNameRules, ...abortSignalRules]
			})
		}
	},
	{
		files: LOCAL_STORAGE_GENERAL_ALLOWLIST,
		rules: {
			'no-restricted-syntax': srcSyntax({ localStorage: false })
		}
	},
	{
		files: LOCAL_STORAGE_QUERY_ALLOWLIST,
		rules: {
			'no-restricted-syntax': srcSyntax({
				localStorage: false,
				extra: [...mutationNameRules, ...abortSignalRules]
			})
		}
	},
	{
		files: LOCAL_STORAGE_SVELTE_ALLOWLIST,
		rules: {
			'no-restricted-syntax': srcSyntax({ localStorage: false, extra: kitRules })
		}
	},
	{
		// Components read through the query hooks in lib/queries, never the client.
		files: ['src/**/*.svelte'],
		rules: {
			'no-restricted-imports': [
				'error',
				{
					paths: [
						{
							name: '$lib/api/client',
							message: 'Read through a query or mutation hook in lib/queries.'
						},
						{
							name: '$lib/api/v3/client',
							message: 'Read through a query or mutation hook in lib/queries.'
						}
					]
				}
			]
		}
	},
	...FEATURES.map(featureBoundary)
);
