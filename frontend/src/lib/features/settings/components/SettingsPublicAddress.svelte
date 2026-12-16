<!--
	The addresses people open DroppedNeedle at, for when a reverse proxy makes
	the server refuse saves with "Origin not allowed": the Public address row
	on Settings > Network.
-->
<script lang="ts">
	import { TriangleAlert } from 'lucide-svelte';
	import {
		createSavePublicAddressMutation,
		getPublicAddressQuery,
		type PublicAddress
	} from '$lib/features/settings/queries/PublicAddressQueries.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ListField from '$lib/ui/ListField.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	const MAX_ADDRESSES = 8;
	const pageAddress = window.location.origin;

	const section = createSettingsSection(
		getPublicAddressQuery(),
		createSavePublicAddressMutation(),
		{
			normalize: (draft: PublicAddress) => ({
				origins: draft.origins.map((row) => row.trim()).filter(Boolean)
			}),
			// Matched on the server's exact wording, which the README quotes
			// too. Reword the server's message and this advice is lost.
			explain: (error) =>
				error.message === 'Origin not allowed'
					? "The server does not accept this page's address yet, so it refused the save. Open DroppedNeedle directly at its own address and port and save there, or run droppedneedle-tool public-address on the host."
					: undefined
		}
	);

	function listsPage(origins: string[]): boolean {
		return origins.some(
			(address) => address.trim().toLowerCase().replace(/\/$/, '') === pageAddress
		);
	}

	function addPageAddress(draft: PublicAddress) {
		draft.origins = [...draft.origins.filter((row) => row.trim()), pageAddress];
	}
</script>

<p class="text-sm text-muted">
	Only needed if saving fails with "Origin not allowed". Most installs never need it.
</p>
<Card variant="note" tone="warning" padding="sm">
	<p class="flex items-start gap-2 text-sm">
		<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
		<span>
			Only list addresses at which this DroppedNeedle opens. A page at a listed address can make
			changes as whoever is signed in.
		</span>
	</p>
</Card>
<QueryBoundary query={section} what="the public address">
	{#snippet children(draft)}
		<ListField
			label="Addresses"
			itemLabel="Address"
			addLabel="Add an address"
			bind:values={draft.origins}
			max={MAX_ADDRESSES}
			mono
			placeholder="https://music.example.com"
			empty="No address listed."
			help="Scheme, host and port, such as https://music.example.com or http://192.168.1.5:8688. No path. Up to {MAX_ADDRESSES}."
			disabled={section.saving}
			error={section.fieldError('origins', 'Addresses')}
		>
			{#snippet actions()}
				<Button
					size="sm"
					disabled={section.saving ||
						listsPage(draft.origins) ||
						draft.origins.length >= MAX_ADDRESSES}
					onclick={() => addPageAddress(draft)}
				>
					Use this page's address
				</Button>
			{/snippet}
		</ListField>
		<SaveBar {...section.bar} />
	{/snippet}
</QueryBoundary>
