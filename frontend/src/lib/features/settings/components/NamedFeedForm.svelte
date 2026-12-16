<!--
	One named feed, new or being edited, inline in the feeds card: its name
	(fixed once saved), address, type, cache time, a note for card makers,
	an optional secret header (masked once stored: the mask keeps it, and a
	new header name needs its value again), and whether a LAN address and
	non-admins are allowed. Test feed reads the draft once through the
	server, the stored secret included. Save feed saves this feed alone.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import { ApiError } from '$lib/api/errors';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import { guardUnsaved, same } from '$lib/ui/settingsSection.svelte';
	import {
		createCreateCardFeedMutation,
		createTestCardFeedMutation,
		createUpdateCardFeedMutation,
		type CardFeedAdminView,
		type CardFeedFormat,
		type TestCardFeedResponse
	} from '$lib/features/settings/queries/cardFeeds.svelte';
	import { testLine } from './customCards';

	interface Props {
		/** The feed to edit; a new feed when unset. */
		feed?: CardFeedAdminView | null;
		/** Names other feeds already have. */
		taken: readonly string[];
		onsaved: (feed: CardFeedAdminView) => void;
		oncancel: () => void;
		/** Edit only: Remove, which the card confirms. */
		onremove?: () => void;
	}

	let { feed = null, taken, onsaved, oncancel, onremove }: Props = $props();

	const SLUG = /^[a-z0-9][a-z0-9-]{0,47}$/;
	const editing = untrack(() => feed);
	let slug = $state(editing?.slug ?? '');
	let url = $state(editing?.url ?? '');
	let format = $state<CardFeedFormat>(editing?.format ?? 'json');
	let minutes = $state(Math.round((editing?.cache_ttl_seconds ?? 300) / 60));
	let description = $state(editing?.description ?? '');
	let headerName = $state(editing?.header_name ?? '');
	let headerValue = $state(editing?.has_secret_header ? SECRET_MASK : '');
	let allowLan = $state(editing?.allow_lan ?? false);
	let allowMembers = $state(editing?.allow_members ?? false);

	const fields = () => ({
		slug,
		url,
		format,
		minutes,
		description,
		headerName,
		headerValue,
		allowLan,
		allowMembers
	});
	const opened = fields();

	/**
	 * This form under the leave guard. Cancel is the explicit discard; the
	 * feeds card asks through `confirmDiscard` before opening another feed.
	 */
	export const form = {
		get dirty() {
			return !same(fields(), opened);
		},
		discard: () => oncancel()
	};
	guardUnsaved(form);

	const create = createCreateCardFeedMutation();
	const update = createUpdateCardFeedMutation();
	const test = createTestCardFeedMutation();
	let result = $state<TestCardFeedResponse | null>(null);
	let problem = $state<{ field: string | null; message: string } | null>(null);

	const saving = $derived(create.isPending || update.isPending);
	const formats: { value: CardFeedFormat; label: string }[] = [
		{ value: 'json', label: 'JSON' },
		{ value: 'rss', label: 'RSS' }
	];

	/** A stored secret goes with its header name: a new name needs the value typed again. */
	function setHeaderName(next: string) {
		if (headerValue === SECRET_MASK && next.trim() !== (editing?.header_name ?? '')) {
			headerValue = '';
		}
		headerName = next;
		result = null;
	}

	function check(): { field: string; message: string } | null {
		if (!editing) {
			if (!SLUG.test(slug)) {
				return { field: 'slug', message: 'Lowercase letters, digits and hyphens, up to 48.' };
			}
			if (taken.includes(slug)) return { field: 'slug', message: 'A feed already has that name.' };
		}
		if (!/^https?:\/\/\S+$/i.test(url.trim())) {
			return { field: 'url', message: 'An http or https address.' };
		}
		if (!Number.isFinite(minutes) || minutes < 1 || minutes > 1440) {
			return { field: 'cache_ttl_seconds', message: 'From 1 to 1440 minutes.' };
		}
		return null;
	}

	const FIELDS = [
		'slug',
		'url',
		'format',
		'cache_ttl_seconds',
		'description',
		'header_name',
		'header_value'
	];

	/** A refused save or test, under the field the server named when it named one of ours. */
	function refused(error: unknown, fallback: string) {
		if (!(error instanceof ApiError) || error.status >= 500)
			return { field: null, message: fallback };
		if (error.status === 400 && typeof error.details === 'object' && error.details !== null) {
			const { field, reason } = error.details as Record<string, unknown>;
			if (typeof field === 'string' && FIELDS.includes(field)) {
				return { field, message: typeof reason === 'string' ? reason : error.message };
			}
		}
		return { field: null, message: error.message };
	}

	const fieldError = (field: string) => (problem?.field === field ? problem.message : null);

	async function runTest() {
		problem = null;
		const keepSecret = Boolean(editing) && headerValue === SECRET_MASK;
		try {
			result = await test.mutateAsync({
				url: url.trim(),
				format,
				allow_lan: allowLan,
				header_name: headerName.trim(),
				header_value: headerValue,
				slug: keepSecret ? editing?.slug : null
			});
		} catch (error) {
			result = null;
			problem = refused(error, "Couldn't test the feed. Try again.");
		}
	}

	async function save() {
		problem = check();
		if (problem) return;
		const fields = {
			url: url.trim(),
			format,
			cache_ttl_seconds: Math.round(minutes) * 60,
			description: description.trim(),
			header_name: headerName.trim(),
			header_value: headerValue,
			allow_lan: allowLan,
			allow_members: allowMembers
		};
		try {
			const saved = editing
				? await update.mutateAsync({ slug: editing.slug, body: fields })
				: await create.mutateAsync({ ...fields, slug });
			onsaved(saved);
		} catch (error) {
			problem = refused(error, "Couldn't save the feed. Try again.");
		}
	}
</script>

<div class="dn-feed-form" role="group" aria-label={editing ? `Edit ${editing.slug}` : 'New feed'}>
	<p class="dn-set-kicker">{editing ? 'Edit feed' : 'New feed'}</p>
	<div class="dn-feed-form__grid">
		{#if editing}
			<div class="dn-feed-form__fixed">
				<span class="text-sm font-semibold">Name</span>
				<span class="dn-feed-form__slug">{editing.slug}</span>
				<span class="text-xs text-muted">Cards ask for it by this name.</span>
			</div>
		{:else}
			<TextField
				label="Name"
				mono
				bind:value={slug}
				maxlength={48}
				help="Cards ask for it by this name."
				error={fieldError('slug')}
			/>
		{/if}
		<TextField
			label="Address"
			type="url"
			mono
			bind:value={() => url, (next: string) => ((url = next), (result = null))}
			placeholder="https://"
			error={fieldError('url')}
		/>
	</div>
	<div class="dn-feed-form__grid">
		<div class="dn-feed-form__type">
			<span class="text-sm font-semibold" aria-hidden="true">Type</span>
			<SegmentedChoice
				label="Type"
				size="sm"
				options={formats}
				bind:value={() => format, (next: CardFeedFormat) => ((format = next), (result = null))}
			/>
		</div>
		<NumberField
			label="Cache for"
			unit="minutes"
			min={1}
			max={1440}
			bind:value={minutes}
			error={fieldError('cache_ttl_seconds')}
		/>
	</div>
	<TextField
		label="Notes for card makers"
		bind:value={description}
		maxlength={200}
		help="Goes into the agent skill, so a card knows what the feed holds."
		error={fieldError('description')}
	/>
	<div class="dn-feed-form__grid">
		<TextField
			label="Secret header name"
			mono
			bind:value={() => headerName, setHeaderName}
			placeholder="Authorization"
			help="Optional."
			error={fieldError('header_name')}
		/>
		<SecretField
			label="Secret header value"
			bind:value={() => headerValue, (next: string) => ((headerValue = next), (result = null))}
			mask={editing?.has_secret_header ? SECRET_MASK : undefined}
			placeholder="Not set"
			error={fieldError('header_value')}
		/>
	</div>
	<ToggleRow
		label="Allow LAN address"
		description="For services on your local network, like Home Assistant."
		bind:checked={() => allowLan, (next: boolean) => ((allowLan = next), (result = null))}
	/>
	<ToggleRow
		label="Allow non-admins"
		description="Members' cards and house cards they see can read it."
		bind:checked={allowMembers}
	/>
	<div class="dn-feed-form__foot">
		<div class="dn-feed-form__test">
			<AsyncButton variant="outline" size="sm" pending={test.isPending} onclick={runTest}>
				Test feed
			</AsyncButton>
			<span role="status" class="dn-feed-form__result">
				{#if result}
					<StatusChip size="sm" tone={result.ok ? 'success' : 'error'} wrap>
						{testLine(result)}
					</StatusChip>
				{/if}
			</span>
		</div>
		<div class="dn-feed-form__acts">
			{#if editing && onremove}
				<Button variant="danger-ghost" size="sm" onclick={onremove}>Remove</Button>
			{/if}
			<Button variant="ghost" size="sm" onclick={oncancel}>Cancel</Button>
			<AsyncButton variant="primary" size="sm" pending={saving} onclick={save}>
				Save feed
			</AsyncButton>
		</div>
	</div>
	{#if result?.ok && result.field_names?.length}
		<p class="dn-feed-form__fields">Fields: {result.field_names.join(', ')}</p>
	{/if}
	{#if problem && (!problem.field || problem.field === 'format')}
		<p class="text-sm text-error" role="alert">{problem.message}</p>
	{/if}
</div>

<style>
	.dn-feed-form {
		display: grid;
		gap: 0.75rem;
		padding: 1rem;
		border: 1px solid var(--dn-edge);
		border-radius: var(--radius-box, 0.75rem);
		background: var(--color-base-100);
	}
	.dn-feed-form__grid {
		display: grid;
		gap: 0.75rem;
	}
	@media (min-width: 768px) {
		.dn-feed-form__grid {
			grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
		}
	}
	.dn-feed-form__fixed,
	.dn-feed-form__type {
		display: grid;
		align-content: start;
		justify-items: start;
		gap: 0.375rem;
	}
	.dn-feed-form__slug {
		font-family: var(--font-mono);
		font-size: 0.875rem;
		overflow-wrap: anywhere;
	}
	.dn-feed-form__foot {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem 0.75rem;
		padding-top: 0.75rem;
		border-top: 1px solid var(--dn-line);
	}
	.dn-feed-form__test,
	.dn-feed-form__acts {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
	}
	.dn-feed-form__result {
		min-width: 0;
	}
	.dn-feed-form__fields {
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		color: var(--dn-muted);
		overflow-wrap: anywhere;
	}
</style>
