/*
	One settings form: a draft seeded from a query, compared with the saved
	copy, saved through a mutation and reported on `SaveBar`.

	const section = createSettingsSection(getThingQuery(), createSaveThingMutation());

	<QueryBoundary query={section} what="the thing settings">
		{#snippet children(draft)}
			<TextField label="Name" bind:value={draft.name} />
			<SaveBar {...section.bar} />
		{/snippet}
	</QueryBoundary>

	A refetch refills the draft only while it has no unsaved edits. A secret
	field keeps the server's mask in the draft, so an untouched secret is sent
	back as the mask and the server keeps the stored value. A 4xx answer shows
	the server's message; anything else a fixed line. When the server refused
	one field, `fieldError(key)` gives its reason, for the field's `error`:
	<TextField label="Name" error={section.fieldError('name')} ... />
	While a section has
	unsaved edits, `confirmLeave` and `UnsavedChangesGuard` ask before the tab
	or page is left, and `confirmDiscard` before one form is closed or swapped.

	A section made inside a page that saves its sections together (a page
	that called `hostSettingsSections` with `join`, as Settings pages do)
	joins that page's one bar by itself: its own `SaveBar` then keeps only
	Test. A page that only `watch`es (a Profile section) keeps each form's
	own bar and hears which drafts are unsaved, `guardUnsaved` ones too.
*/
import { getContext, setContext, untrack } from 'svelte';
import { SvelteSet } from 'svelte/reactivity';
import { ApiError } from '$lib/api/errors';
import { applyEffects, integrationStatusChanged } from '$lib/queries/effects';
import { authStore } from '$lib/stores/authStore.svelte';

interface QueryLike<T> {
	data: T | undefined;
	isPending: boolean;
	isError: boolean;
	error: unknown;
	refetch: () => unknown;
}

/** `query` seen through `pick`, for a form over part of what it reads. */
export function pickQuery<Q, T>(query: QueryLike<Q>, pick: (data: Q) => T): QueryLike<T> {
	return {
		get data() {
			const data = query.data;
			return data === undefined ? undefined : pick(data);
		},
		get isPending() {
			return query.isPending;
		},
		get isError() {
			return query.isError;
		},
		get error() {
			return query.error;
		},
		refetch: () => query.refetch()
	};
}

/**
 * A form over some of a stored record's fields when other pages edit the
 * rest (see `split` below).
 */
export interface SplitRecord<T> {
	/** True for the fields this form shows; the rest are edited elsewhere. */
	owns: (field: string) => boolean;
	/** Reads the record again as stored now; throws when it cannot. */
	read: () => Promise<T>;
}

/** `split.read` for a query: reads it again now, and throws when that fails. */
export async function readAgain<T>(
	refetch: () => Promise<{ data: T | undefined; error: unknown }>
): Promise<T> {
	const answer = await refetch();
	if (answer.error || answer.data === undefined) {
		throw answer.error ?? new Error('The settings did not read.');
	}
	return answer.data;
}

interface MutationLike<T> {
	mutateAsync: (body: T) => Promise<T>;
	isPending: boolean;
}

export interface SettingsStatus {
	tone: 'success' | 'error' | 'info';
	message: string;
}

/** What a connection test found. */
export interface TestOutcome {
	passed: boolean;
	message: string;
}

export interface SettingsSectionOptions<T> {
	/**
	 * Runs the Test button. It gets the live draft and may fill fields in it,
	 * such as a user picked from what the test found.
	 */
	test?: (draft: T) => Promise<TestOutcome>;
	/**
	 * Tidies a draft before it is compared or saved, e.g. trims a list and
	 * drops its blank rows.
	 */
	normalize?: (draft: T) => T;
	/**
	 * For a form over some fields of a record other pages also edit. Its
	 * other fields count as the record last read, so an edit elsewhere never
	 * shows as unsaved here; and a save reads the record again first and sends
	 * only the fields changed here over it, so an older tab or another page's
	 * save is never undone. When that read fails, nothing is saved.
	 */
	split?: SplitRecord<T>;
	/** Replaces the message shown for a refused save. */
	explain?: (error: ApiError) => string | undefined;
	/** Re-reads which integrations are connected after a save (the sidebar dots). */
	refreshIntegration?: boolean;
	/** Replaces "Saved." after a save. */
	savedMessage?: string;
	/** Additional dirty signal coordinated with this section's SaveBar and leave guard. */
	extraDirty?: () => boolean;
	/** Called alongside `discard()` when the leave guard or caller discards unsaved edits. */
	onDiscardExtra?: () => void;
	/**
	 * A check that runs before the save is sent, such as a preview the person
	 * confirms. Runs in both standalone sections and joined pages; for split
	 * sections, `split.read()` runs first so `effectiveDraft` and `freshSaved`
	 * reflect the exact merged payload about to be written. False stops the
	 * save with nothing saved; a throw stops it and says why.
	 */
	beforeSave?: (effectiveDraft: T, freshSaved: T) => Promise<boolean>;
	/**
	 * True when the unsaved draft widens automatic file writes relative to the
	 * saved copy: switches `SaveBar` to amber warning tone with "Review and save".
	 */
	widensWrites?: (draft: T, saved: T) => boolean;
	/** What must be fixed before the draft can be saved, and in which field, or null. Holds Save. */
	blocked?: (draft: T) => { field: keyof T & string; reason: string } | null;
	/** On a page, the row that shows `field`, when the form spans several rows. */
	rowOf?: (field: string) => string | undefined;
	/**
	 * On a page, what the save bar calls this form when it is one of several in
	 * a row ("Ada's quota", a plugin's name), in place of the row's title.
	 */
	name?: () => string;
}

/** One section, as the page that saves its sections together sees it. */
export interface JoinedSection {
	readonly dirty: boolean;
	/** True when this section's unsaved draft widens automatic file writes. */
	readonly widensWrites: boolean;
	/** The top-level fields with unsaved edits. */
	readonly changed: string[];
	readonly blocked: { field: string; reason: string } | null;
	/** The field the last save refused, or null. */
	readonly refused: string | null;
	/** That refusal's field name on screen and the server's reason, or null. */
	readonly refusal: { label: string; reason: string } | null;
	readonly rowOf?: (field: string) => string | undefined;
	/** What the save bar calls it in place of its row's title. */
	readonly name?: string;
	beforeSave?: () => Promise<boolean>;
	/** Saves; true when it was stored. A refusal stays on the section. */
	save(): Promise<boolean>;
	discard(): void;
	/** The last save's error line, or null. */
	readonly error: string | null;
}

/** A page that holds settings sections. */
export interface SettingsSectionHost {
	/**
	 * Saves the page's sections together. Called while the section's
	 * component initialises; returns the leave.
	 */
	join?(section: JoinedSection): () => void;
	/**
	 * Hears a draft made on the page, form or not, while it lives. Called
	 * while its component initialises; returns the leave.
	 */
	watch?(draft: { readonly dirty: boolean }): () => void;
}

const HOST = Symbol('settings-section-host');

/** Makes the calling component's page the host of every section made inside it. */
export function hostSettingsSections(host: SettingsSectionHost): void {
	setContext(HOST, host);
}

const SAVED_CLEARS_AFTER_MS = 5000;

interface Guarded {
	readonly dirty: boolean;
	discard(): void;
}

const mounted = new SvelteSet<Guarded>();
// The step waiting on the guard's answer, and the drafts Discard drops:
// every mounted one when `only` is unset.
let pendingLeave = $state<{ proceed: () => void; only?: readonly Guarded[] } | null>(null);

/**
 * Keeps a draft that is not a settings form (a board being arranged) under
 * `UnsavedChangesGuard` and `confirmLeave` while its component is mounted.
 * Call while the component initialises.
 */
export function guardUnsaved(draft: { readonly dirty: boolean; discard(): void }): void {
	const leave = getContext<SettingsSectionHost | undefined>(HOST)?.watch?.(draft);
	if (leave) $effect(() => leave);
	$effect(() => {
		mounted.add(draft);
		return () => {
			mounted.delete(draft);
			// a leave the guard was asking about has nothing left to ask
			if (!hasUnsavedSettings()) pendingLeave = null;
		};
	});
}

/** True while any settings section on screen has unsaved edits. */
export function hasUnsavedSettings(): boolean {
	return [...mounted].some((section) => section.dirty);
}

/**
 * Runs `proceed` now when nothing is unsaved; otherwise asks first, through
 * the `UnsavedChangesGuard` on the page.
 */
export function confirmLeave(proceed: () => void): void {
	if (hasUnsavedSettings()) pendingLeave = { proceed };
	else proceed();
}

/**
 * Runs `proceed` now unless one of `drafts` has unsaved edits; otherwise asks
 * first, and Discard drops those drafts alone. For closing or swapping one
 * form while the rest of the page stays.
 */
export function confirmDiscard(drafts: readonly Guarded[], proceed: () => void): void {
	if (drafts.some((draft) => draft.dirty)) pendingLeave = { proceed, only: drafts };
	else proceed();
}

/** The leave the guard is asking about, if any. */
export const unsavedLeave = {
	get pending() {
		return pendingLeave !== null;
	},
	/** Drops the unsaved drafts it asked about and carries on. */
	confirm() {
		const leave = pendingLeave;
		pendingLeave = null;
		for (const draft of leave?.only ?? mounted) if (draft.dirty) draft.discard();
		leave?.proceed();
	},
	cancel() {
		pendingLeave = null;
	}
};

export function same(a: unknown, b: unknown): boolean {
	if (Object.is(a, b)) return true;
	if (typeof a !== 'object' || typeof b !== 'object' || a === null || b === null) return false;
	if (Array.isArray(a) !== Array.isArray(b)) return false;
	const keysA = Object.keys(a);
	const keysB = Object.keys(b);
	if (keysA.length !== keysB.length) return false;
	return keysA.every(
		(key) =>
			Object.hasOwn(b, key) &&
			same((a as Record<string, unknown>)[key], (b as Record<string, unknown>)[key])
	);
}

interface RefusedField {
	field: string;
	reason: string;
}

/** The field a 400 refused, from the settings routes' `details`. */
export function refusedField(error: unknown): RefusedField | null {
	if (!(error instanceof ApiError) || error.status !== 400) return null;
	const details = error.details;
	if (typeof details !== 'object' || details === null) return null;
	const { field, reason } = details as Record<string, unknown>;
	return typeof field === 'string' && typeof reason === 'string' ? { field, reason } : null;
}

function spokenKey(key: string): string {
	const words = key.replaceAll('_', ' ');
	return words.charAt(0).toUpperCase() + words.slice(1);
}

function failureMessage(
	error: unknown,
	fallback: string,
	explain?: (error: ApiError) => string | undefined
): string {
	if (error instanceof ApiError && error.status >= 400 && error.status < 500) {
		return explain?.(error) ?? error.message;
	}
	return fallback;
}

/** Call while a component initialises: it registers effects. */
export function createSettingsSection<T extends object>(
	query: QueryLike<T>,
	mutation: MutationLike<T>,
	options: SettingsSectionOptions<T> = {}
) {
	const normalize = (value: T): T => (options.normalize ? options.normalize(value) : value);
	// A split form's other fields, as the record last read.
	const tidy = (value: T): T => {
		const split = options.split;
		const base = saved;
		if (!split || !base) return normalize(value);
		const merged = { ...base } as Record<string, unknown>;
		for (const [key, field] of Object.entries(value)) if (split.owns(key)) merged[key] = field;
		return normalize(merged as T);
	};
	const found = getContext<SettingsSectionHost | undefined>(HOST);
	// A page that saves its sections together; otherwise the form keeps its own bar.
	const host = found?.join ? { join: found.join } : undefined;

	// The server's copy: the query's data, or a save's answer when that is newer.
	let saved = $state.raw<T | undefined>(undefined);
	// The copy the draft started from: what a split form's save counts its changes against.
	let origin: T | undefined;
	let draft = $state<T | undefined>(undefined);
	let status = $state<SettingsStatus | null>(null);
	let refused = $state<RefusedField | null>(null);
	let lastError = $state<unknown>(null);
	// The on-screen names the form passed to `fieldError`, for the save line.
	const fieldLabels: Record<string, string> = {};
	let testing = $state(false);
	let testPassed = $state(false);
	let checking = $state(false);
	let clearTimer: ReturnType<typeof setTimeout> | undefined;
	// Payload already merged with `split.read()` and approved by `beforeSave`
	// during a joined page's pre-save check, so `save()` sends the exact body
	// that was reviewed without re-reading.
	let prepared: { snapshot: T; body: T } | null = null;

	const dirty = $derived(
		draft !== undefined &&
			saved !== undefined &&
			!same(tidy($state.snapshot(draft) as T), tidy(saved))
	);
	const widensWrites = $derived(
		dirty &&
			draft !== undefined &&
			saved !== undefined &&
			Boolean(options.widensWrites?.(tidy($state.snapshot(draft) as T), tidy(saved)))
	);

	function setStatus(next: SettingsStatus | null, clears = false) {
		clearTimeout(clearTimer);
		status = next;
		refused = null;
		if (clears) clearTimer = setTimeout(() => (status = null), SAVED_CLEARS_AFTER_MS);
	}

	function adopt(latest: T) {
		const untouched =
			draft === undefined ||
			saved === undefined ||
			same(tidy($state.snapshot(draft) as T), tidy(saved));
		saved = latest;
		if (untouched) {
			draft = structuredClone(latest);
			origin = latest;
		}
	}

	// Runs before the markup reads the draft, so the form never renders empty.
	$effect.pre(() => {
		const latest = query.data;
		if (latest !== undefined) untrack(() => adopt(latest));
	});

	const entry: Guarded = {
		get dirty() {
			return dirty || Boolean(options.extraDirty?.());
		},
		discard() {
			discard();
			options.onDiscardExtra?.();
		}
	};
	$effect(() => {
		mounted.add(entry);
		return () => {
			mounted.delete(entry);
			clearTimeout(clearTimer);
		};
	});
	const unwatch = found?.watch?.(entry);
	if (unwatch) $effect(() => unwatch);
	if (host) {
		const leave = host.join({
			get dirty() {
				return entry.dirty;
			},
			get widensWrites() {
				return widensWrites;
			},
			get changed() {
				if (draft === undefined || saved === undefined) return [];
				const now = tidy($state.snapshot(draft) as T) as Record<string, unknown>;
				const was = tidy(saved) as Record<string, unknown>;
				return Object.keys(now).filter((key) => !same(now[key], was[key]));
			},
			get blocked() {
				return draft === undefined || !options.blocked ? null : options.blocked(draft);
			},
			get refused() {
				return refused?.field ?? null;
			},
			get refusal() {
				return refused
					? {
							label: fieldLabels[refused.field] ?? spokenKey(refused.field),
							reason: refused.reason
						}
					: null;
			},
			get error() {
				return status?.tone === 'error' ? status.message : null;
			},
			rowOf: options.rowOf,
			get name() {
				return options.name?.();
			},
			beforeSave: options.beforeSave
				? async () => {
						prepared = null;
						lastError = null;
						setStatus(null);
						const resolved = await resolveBody();
						if (!resolved) {
							throw new Error(
								status?.tone === 'error'
									? status.message
									: "Couldn't read the latest settings, so nothing was saved. Try again."
							);
						}
						const ok = await options.beforeSave!(resolved.body, resolved.base);
						if (!ok) return false;
						prepared = { snapshot: resolved.raw, body: resolved.body };
						return true;
					}
				: undefined,
			save,
			discard: entry.discard
		});
		$effect(() => leave);
	}

	function discard() {
		prepared = null;
		if (saved !== undefined) {
			draft = structuredClone(saved);
			origin = saved;
		}
		lastError = null;
		setStatus(null);
	}

	/** Replace both `saved` and `draft` atomically after an out-of-band server write. */
	function adoptSaved(next: T) {
		prepared = null;
		saved = next;
		draft = structuredClone(next);
		origin = next;
		lastError = null;
		setStatus(null);
	}

	async function resolveBody(): Promise<{ raw: T; local: T; body: T; base: T } | null> {
		if (draft === undefined) return null;
		const raw = $state.snapshot(draft) as T;
		const local = tidy(raw);
		const split = options.split;
		if (!split) {
			return { raw, local, body: local, base: saved ? tidy(saved) : local };
		}
		const from = origin ? tidy(origin) : undefined;
		let fresh: T;
		try {
			fresh = await split.read();
		} catch (error) {
			lastError = error;
			setStatus({
				tone: 'error',
				message: "Couldn't read the latest settings, so nothing was saved. Try again."
			});
			return null;
		}
		const merged = { ...fresh } as Record<string, unknown>;
		const now = local as Record<string, unknown>;
		const was = from as Record<string, unknown> | undefined;
		for (const key of Object.keys(now)) {
			if (split.owns(key) && (!was || !same(now[key], was[key]))) merged[key] = now[key];
		}
		return { raw, local, body: normalize(merged as T), base: normalize(fresh) };
	}

	async function save(): Promise<boolean> {
		if (draft === undefined) return false;
		const ready = prepared;
		prepared = null;
		lastError = null;
		setStatus(null);
		const currentRaw = $state.snapshot(draft) as T;
		let body: T;
		if (ready && same(ready.snapshot, currentRaw)) {
			body = ready.body;
		} else {
			if (!host && options.beforeSave) checking = true;
			try {
				const resolved = await resolveBody();
				if (!resolved) return false;
				if (!host && options.beforeSave) {
					const ok = await options.beforeSave(resolved.body, resolved.base);
					if (!ok) return false;
				}
				body = resolved.body;
			} catch (error) {
				lastError = error;
				const message =
					error instanceof Error && !(error instanceof ApiError) && error.message
						? error.message
						: failureMessage(error, 'Could not save. Try again.', options.explain);
				setStatus({ tone: 'error', message });
				return false;
			} finally {
				checking = false;
			}
		}
		try {
			const stored = await mutation.mutateAsync(body);
			saved = stored;
			draft = structuredClone(stored);
			origin = stored;
			// on a page, the page's bar says it saved
			if (!host) setStatus({ tone: 'success', message: options.savedMessage ?? 'Saved.' }, true);
			if (options.refreshIntegration) await refreshIntegration();
			return true;
		} catch (error) {
			lastError = error;
			const field = refusedField(error);
			const explained = error instanceof ApiError ? options.explain?.(error) : undefined;
			setStatus({
				tone: 'error',
				message:
					field && !explained
						? `${fieldLabels[field.field] ?? spokenKey(field.field)}: ${field.reason}`
						: failureMessage(error, 'Could not save. Try again.', options.explain)
			});
			refused = field;
			return false;
		}
	}

	async function test() {
		if (draft === undefined || !options.test) return;
		testing = true;
		setStatus(null);
		try {
			const outcome = await options.test(draft);
			testPassed = outcome.passed;
			setStatus({ tone: outcome.passed ? 'success' : 'error', message: outcome.message });
		} catch (error) {
			testPassed = false;
			setStatus({ tone: 'error', message: failureMessage(error, 'Could not run the test.') });
		} finally {
			testing = false;
		}
	}

	return {
		/** The editable copy, undefined until the query first loads. Same as `data`. */
		get draft() {
			return draft;
		},
		/** The server's copy. */
		get saved() {
			return saved;
		},
		get dirty() {
			return dirty;
		},
		get widensWrites() {
			return widensWrites;
		},
		get saving() {
			return mutation.isPending || checking;
		},
		get testing() {
			return testing;
		},
		/** The last test passed. */
		get testPassed() {
			return testPassed;
		},
		get status() {
			return status;
		},
		get lastError() {
			return lastError;
		},
		adoptSaved,
		/** Why the last save refused this field, or null. `label` names it on the save line. */
		fieldError(field: string, label?: string): string | null {
			if (label) fieldLabels[field] = label;
			return refused?.field === field ? refused.reason : null;
		},
		// The query's shape, so the section can be handed to QueryBoundary.
		get data() {
			return draft;
		},
		get isPending() {
			return query.isPending || (query.data !== undefined && draft === undefined);
		},
		get isError() {
			return query.isError;
		},
		get error() {
			return query.error;
		},
		refetch: () => query.refetch(),
		/** SaveBar's props: `<SaveBar {...section.bar} />`. */
		get bar() {
			return {
				onsave: save,
				ondiscard: discard,
				dirty,
				saving: mutation.isPending || checking,
				status,
				disabled: draft !== undefined && Boolean(options.blocked?.(draft)),
				joined: Boolean(host),
				tone: (widensWrites ? 'warning' : 'primary') as 'primary' | 'warning',
				...(widensWrites ? { saveLabel: 'Review and save' } : {}),
				...(options.test ? { ontest: test, testing } : {})
			};
		},
		save,
		discard,
		test
	};
}

async function refreshIntegration() {
	try {
		await applyEffects(integrationStatusChanged(authStore.user?.id));
	} catch {
		// The dots catch up on the next page load.
	}
}

export type SettingsSection<T extends object> = ReturnType<typeof createSettingsSection<T>>;
