<!--
	ListenBrainz-compatible scrobble servers, under Services: the admin's
	curated list of named servers (up to 10) each person may link with their
	own token. A table on a wider screen and stacked rows on a phone. Add and
	Edit open the form inline; an address change with linked people asks first,
	and Remove and Off confirm.
-->
<script lang="ts">
	import { Pencil, Plus } from 'lucide-svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import {
		createDeleteScrobbleServerMutation,
		getAdminScrobbleServersQuery,
		type ScrobbleServerView,
		type ServerCheck
	} from '$lib/features/settings/queries/scrobbleServers.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { confirmDiscard } from '$lib/ui/settingsSection.svelte';
	import ScrobbleServerForm from './ScrobbleServerForm.svelte';

	const MAX_SERVERS = 10;
	// The open form for Add server: not a server id, which is a generated id.
	const NEW = '__new__';
	const servers = getAdminScrobbleServersQuery(() => true);
	const remove = createDeleteScrobbleServerMutation();
	const phone = new MediaQuery('max-width: 767px');

	/** The server whose form is open, or `NEW` for Add server. */
	let open = $state<string | null>(null);
	let openForm = $state<ScrobbleServerForm>();
	let removing = $state<ScrobbleServerView | null>(null);
	let checkNote = $state<{ name: string; check: ServerCheck } | null>(null);

	/** Opens another server's form, asking first when the open one has edits. */
	function openServer(next: string) {
		if (openForm) confirmDiscard([openForm.form], () => (open = next));
		else open = next;
	}

	function saved(server: ScrobbleServerView, check: ServerCheck | null) {
		open = null;
		checkNote = check ? { name: server.name, check } : null;
		toastStore.show({ message: `${server.name} saved`, type: 'success' });
	}

	function checkLine(check: ServerCheck): string {
		switch (check) {
			case 'answers':
				return 'The server answered as a ListenBrainz API.';
			case 'no_token_check':
				return 'The server answered, but has no token check.';
			case 'not_listenbrainz':
				return 'The server did not answer like a ListenBrainz API.';
			case 'unreachable':
				return 'The server did not answer.';
		}
	}

	const checkTone = (check: ServerCheck): 'success' | 'warning' | 'error' =>
		check === 'answers' ? 'success' : check === 'no_token_check' ? 'warning' : 'error';

	const host = (address: string) => address.replace(/^https?:\/\//i, '');

	function lastSent(seconds: number | null | undefined): string {
		if (seconds == null) return 'Never';
		const minutes = Math.floor((Date.now() / 1000 - seconds) / 60);
		if (minutes < 1) return 'just now';
		if (minutes < 60) return `${minutes} min ago`;
		const hours = Math.floor(minutes / 60);
		if (hours < 24) return `${hours} h ago`;
		return `${Math.floor(hours / 24)} d ago`;
	}

	const linkedText = (count: number) => `${count} ${count === 1 ? 'person' : 'people'}`;

	async function confirmRemove() {
		const server = removing;
		if (!server) return;
		await remove.mutateAsync(server.id);
		open = null;
		toastStore.show({ message: `${server.name} removed`, type: 'success' });
	}
</script>

{#snippet status(server: ScrobbleServerView)}
	<StatusChip size="xs" tone={server.enabled ? 'success' : 'neutral'}>
		{server.enabled ? 'On' : 'Off'}
	</StatusChip>
{/snippet}

{#snippet name(server: ScrobbleServerView)}
	<span class="dn-scrobblers__name">{server.name}</span>
	<span class="dn-scrobblers__address" title={server.base_url}>{host(server.base_url)}</span>
{/snippet}

{#snippet form(server: ScrobbleServerView | null, taken: string[])}
	<ScrobbleServerForm
		bind:this={openForm}
		{server}
		{taken}
		onsaved={saved}
		oncancel={() => (open = null)}
		onremove={server ? () => (removing = server) : undefined}
	/>
{/snippet}

<div>
	{#if checkNote}
		<div class="mb-3 flex flex-wrap items-center gap-2" role="status">
			<StatusChip size="xs" tone={checkTone(checkNote.check)}>{checkNote.name}</StatusChip>
			<span class="text-sm text-muted">{checkLine(checkNote.check)}</span>
		</div>
	{/if}
	<QueryBoundary query={servers} what="the scrobble servers">
		{#snippet children(answer)}
			{@const taken = answer.map((server) => server.name)}
			<div class="space-y-3">
				{#if answer.length === 0}
					<p class="text-sm text-muted">No servers yet.</p>
				{:else if phone.current}
					<ul class="dn-scrobblers__list">
						{#each answer as server (server.id)}
							<li>
								{#if open === server.id}
									{@render form(server, taken)}
								{:else}
									<div class="dn-scrobblers__row">
										<span class="dn-scrobblers__cell">
											{@render name(server)}
											<span class="dn-scrobblers__facts">
												{server.enabled ? 'On' : 'Off'}<span aria-hidden="true">
													&nbsp;·&nbsp;
												</span>{linkedText(server.linked_users)}<span aria-hidden="true">
													&nbsp;·&nbsp;
												</span>Last sent
												{lastSent(server.last_sent_at)}
											</span>
										</span>
										<Button
											variant="ghost"
											size="sm"
											icon={Pencil}
											aria-label="Edit {server.name}"
											onclick={() => openServer(server.id)}
										>
											Edit
										</Button>
									</div>
								{/if}
							</li>
						{/each}
					</ul>
				{:else}
					<div class="overflow-x-auto">
						<table class="dn-scrobblers__table">
							<thead>
								<tr>
									<th scope="col">Name</th>
									<th scope="col">Status</th>
									<th scope="col">Linked</th>
									<th scope="col">Last sent</th>
									<th scope="col"><span class="sr-only">Edit</span></th>
								</tr>
							</thead>
							<tbody>
								{#each answer as server (server.id)}
									{#if open === server.id}
										<tr>
											<td colspan="5">{@render form(server, taken)}</td>
										</tr>
									{:else}
										<tr>
											<td><span class="dn-scrobblers__cell">{@render name(server)}</span></td>
											<td>{@render status(server)}</td>
											<td class="dn-scrobblers__mono">{linkedText(server.linked_users)}</td>
											<td class="dn-scrobblers__mono">{lastSent(server.last_sent_at)}</td>
											<td class="dn-scrobblers__edit">
												<Button
													variant="ghost"
													size="sm"
													icon={Pencil}
													aria-label="Edit {server.name}"
													onclick={() => openServer(server.id)}
												>
													Edit
												</Button>
											</td>
										</tr>
									{/if}
								{/each}
							</tbody>
						</table>
					</div>
				{/if}
				{#if open === NEW}
					{@render form(null, taken)}
				{:else}
					<Button
						variant="outline"
						size="sm"
						icon={Plus}
						disabled={answer.length >= MAX_SERVERS}
						title={answer.length >= MAX_SERVERS
							? `${MAX_SERVERS} of ${MAX_SERVERS} servers. Remove one to add another.`
							: undefined}
						onclick={() => openServer(NEW)}
					>
						Add server
					</Button>
				{/if}
			</div>
		{/snippet}
	</QueryBoundary>
</div>

<ConfirmDialog
	bind:open={
		() => removing !== null,
		(shown: boolean) => {
			if (!shown) removing = null;
		}
	}
	title="Remove {removing?.name ?? 'this server'}?"
	message={removing && removing.linked_users > 0
		? `Removing it disconnects ${linkedText(removing.linked_users)} and drops plays waiting to send.`
		: 'No one is linked to it.'}
	confirmLabel="Remove server"
	tone="danger"
	onconfirm={confirmRemove}
/>

<style>
	.dn-scrobblers__table {
		width: 100%;
		border-collapse: collapse;
		font-size: 0.875rem;
	}
	.dn-scrobblers__table th {
		padding: 0.375rem 0.5rem;
		border-bottom: 1px solid var(--dn-line);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.1em;
		text-align: left;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-scrobblers__table td {
		padding: 0.5rem;
		border-bottom: 1px solid var(--dn-line);
		vertical-align: middle;
	}
	.dn-scrobblers__mono {
		font-family: var(--font-mono);
		font-size: 0.8125rem;
		font-variant-numeric: tabular-nums;
		white-space: nowrap;
	}
	.dn-scrobblers__edit {
		text-align: right;
	}
	.dn-scrobblers__cell {
		display: grid;
		gap: 0.125rem;
		min-width: 0;
	}
	.dn-scrobblers__name {
		overflow-wrap: anywhere;
		font-family: var(--font-mono);
		font-size: 0.8125rem;
		font-weight: 600;
	}
	.dn-scrobblers__address {
		max-width: 22rem;
		overflow: hidden;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		color: var(--dn-muted);
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.dn-scrobblers__list {
		display: grid;
		margin: 0;
		padding: 0;
		list-style: none;
	}
	.dn-scrobblers__row {
		display: flex;
		align-items: flex-start;
		justify-content: space-between;
		gap: 0.75rem;
		padding: 0.625rem 0;
		border-bottom: 1px solid var(--dn-line);
	}
	.dn-scrobblers__facts {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		letter-spacing: 0.04em;
		color: var(--dn-muted);
	}
</style>
