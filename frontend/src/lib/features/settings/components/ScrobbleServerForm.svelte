<!--
	One admin-listed ListenBrainz-compatible scrobble server, new or being
	edited, inline in the servers card. Name, normalized address and whether
	people may send plays. Editing the address with linked people, or turning
	a server off, asks first what will be cleared or dropped.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import { ApiError } from '$lib/api/errors';
	import {
		createCreateScrobbleServerMutation,
		createUpdateScrobbleServerMutation,
		type ScrobbleServerView,
		type ServerCheck
	} from '$lib/features/settings/queries/scrobbleServers.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { guardUnsaved, same } from '$lib/ui/settingsSection.svelte';

	interface Props {
		/** The server to edit; a new server when unset. */
		server?: ScrobbleServerView | null;
		/** Names other servers already have. */
		taken: readonly string[];
		onsaved: (server: ScrobbleServerView, check: ServerCheck | null) => void;
		oncancel: () => void;
		/** Edit only: Remove, which the card confirms. */
		onremove?: () => void;
	}

	let { server = null, taken, onsaved, oncancel, onremove }: Props = $props();

	const editing = untrack(() => server);
	let name = $state(editing?.name ?? '');
	let baseUrl = $state(editing?.base_url ?? '');
	let enabled = $state(editing?.enabled ?? true);
	let problem = $state<{ field: string | null; message: string } | null>(null);
	let confirmKind = $state<'address' | 'off' | null>(null);

	const fields = () => ({ name, baseUrl, enabled });
	const opened = fields();

	/** This form under the leave guard; the card asks before switching forms. */
	export const form = {
		get dirty() {
			return !same(fields(), opened);
		},
		discard: () => oncancel()
	};
	guardUnsaved(form);

	const create = createCreateScrobbleServerMutation();
	const update = createUpdateScrobbleServerMutation();
	const saving = $derived(create.isPending || update.isPending);

	const FIELDS = ['name', 'base_url', 'enabled'];

	function check(): { field: string; message: string } | null {
		const trimmed = name.trim();
		if (!trimmed || trimmed.length > 48) {
			return { field: 'name', message: 'A name of 1 to 48 characters.' };
		}
		if (!editing && taken.some((other) => other.toLowerCase() === trimmed.toLowerCase())) {
			return { field: 'name', message: 'A server already has that name.' };
		}
		if (!/^https?:\/\/\S+$/i.test(baseUrl.trim())) {
			return { field: 'base_url', message: 'An http or https address.' };
		}
		return null;
	}

	function refused(error: unknown, fallback: string) {
		if (!(error instanceof ApiError) || error.status >= 500) {
			return { field: null, message: fallback };
		}
		if (error.details && typeof error.details === 'object') {
			const { field } = error.details as Record<string, unknown>;
			if (typeof field === 'string' && FIELDS.includes(field)) {
				return { field, message: error.message };
			}
		}
		return { field: null, message: error.message };
	}

	const fieldError = (field: string) => (problem?.field === field ? problem.message : null);

	async function saveNow() {
		const body = { name: name.trim(), base_url: baseUrl.trim(), enabled };
		const saved = editing
			? await update.mutateAsync({ id: editing.id, body })
			: await create.mutateAsync(body);
		onsaved(saved.server, saved.check ?? null);
	}

	async function submit() {
		problem = check();
		if (problem) return;
		const urlChanged = editing ? baseUrl.trim() !== editing.base_url : false;
		if (editing && urlChanged && editing.linked_users > 0) {
			confirmKind = 'address';
			return;
		}
		if (editing && editing.enabled && !enabled) {
			confirmKind = 'off';
			return;
		}
		try {
			await saveNow();
		} catch (error) {
			problem = refused(error, "Couldn't save the server. Try again.");
		}
	}

	async function confirmSave() {
		try {
			await saveNow();
		} catch (error) {
			const next = refused(error, "Couldn't save the server. Try again.");
			problem = next;
			throw new Error(next.message, { cause: error });
		}
	}

	const people = (linked: number) =>
		linked === 1
			? '1 person will need to add their token again'
			: `${linked} people will need to add their token again`;
</script>

<div
	class="dn-scrobble-form"
	role="group"
	aria-label={editing ? `Edit ${editing.name}` : 'New server'}
>
	<p class="dn-set-kicker">{editing ? 'Edit server' : 'New server'}</p>
	<div class="dn-scrobble-form__grid">
		<TextField label="Name" bind:value={name} maxlength={48} error={fieldError('name')} />
		<TextField
			label="Address"
			type="url"
			mono
			bind:value={baseUrl}
			placeholder="https://koito.example/apis/listenbrainz"
			error={fieldError('base_url')}
		/>
	</div>
	<ToggleRow
		label="On"
		description="People can link and scrobble to this server."
		bind:checked={enabled}
	/>
	<div class="dn-scrobble-form__foot">
		{#if problem && !problem.field}
			<p class="text-sm text-error" role="alert">{problem.message}</p>
		{/if}
		<div class="dn-scrobble-form__acts">
			{#if editing && onremove}
				<Button variant="danger-ghost" size="sm" onclick={onremove}>Remove</Button>
			{/if}
			<Button variant="ghost" size="sm" onclick={oncancel}>Cancel</Button>
			<AsyncButton variant="primary" size="sm" pending={saving} onclick={submit}>
				Save server
			</AsyncButton>
		</div>
	</div>
	<ConfirmDialog
		bind:open={
			() => confirmKind !== null,
			(shown: boolean) => {
				if (!shown) confirmKind = null;
			}
		}
		title={confirmKind === 'address'
			? 'Change the server address?'
			: `Turn ${editing?.name ?? 'the server'} off?`}
		message={confirmKind === 'address'
			? `${people(editing?.linked_users ?? 0)}; plays waiting to send are dropped.`
			: 'Waiting plays are dropped. Linked tokens are kept.'}
		confirmLabel={confirmKind === 'address' ? 'Change address' : 'Turn off'}
		tone="warning"
		onconfirm={confirmSave}
	/>
</div>

<style>
	.dn-scrobble-form {
		display: grid;
		gap: 0.75rem;
		padding: 1rem;
		border: 1px solid var(--dn-edge);
		border-radius: var(--radius-box, 0.75rem);
		background: var(--color-base-100);
	}
	.dn-scrobble-form__grid {
		display: grid;
		gap: 0.75rem;
	}
	@media (min-width: 768px) {
		.dn-scrobble-form__grid {
			grid-template-columns: minmax(0, 1fr) minmax(0, 1.4fr);
		}
	}
	.dn-scrobble-form__foot {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem 0.75rem;
		padding-top: 0.75rem;
		border-top: 1px solid var(--dn-line);
	}
	.dn-scrobble-form__acts {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
		margin-left: auto;
	}
</style>
