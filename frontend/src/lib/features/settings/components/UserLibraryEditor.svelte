<!--
	One person's library on Settings > Users: Whole (every album on the
	server) or Own (only what they add), and whether their adds wait in
	Approvals. Only a plain user's adds can wait. It saves with the page.
-->
<script lang="ts">
	import {
		createSetAccountLibraryMutation,
		type AccountLibrary,
		type AdminUser
	} from '$lib/features/settings/queries/AdminUsersQueries.svelte';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	interface Props {
		user: AdminUser;
	}

	let { user }: Props = $props();

	const save = createSetAccountLibraryMutation();
	const section = createSettingsSection<AccountLibrary>(
		{
			get data() {
				return { library_mode: user.library_mode, adds_need_approval: user.adds_need_approval };
			},
			isPending: false,
			isError: false,
			error: null,
			refetch: () => undefined
		},
		{
			mutateAsync: async (library) => {
				const saved = await save.mutateAsync({ userId: user.id, library });
				return { library_mode: saved.library_mode, adds_need_approval: saved.adds_need_approval };
			},
			get isPending() {
				return save.isPending;
			}
		},
		{
			get savedMessage() {
				return `Library saved for ${user.display_name}.`;
			},
			name: () => `${user.display_name}'s library`
		}
	);

	/** The section, for closing this editor through `confirmDiscard`. */
	export const form = section;
</script>

<Card variant="bordered" padding="sm">
	<QueryBoundary query={section} what="this person's library">
		{#snippet children(draft)}
			<div class="space-y-1">
				<h4 class="dn-set-kicker">Library</h4>
				<div class="flex flex-wrap items-center gap-x-3 gap-y-1">
					<SegmentedChoice
						label="Library"
						size="sm"
						options={[
							{ value: 'whole', label: 'Whole' },
							{ value: 'own', label: 'Own' }
						]}
						bind:value={draft.library_mode}
					/>
					<span class="text-xs text-muted">
						Whole sees every album. Own sees only what {user.display_name} adds.
					</span>
				</div>
			</div>
			<ToggleRow
				label="Adds need approval"
				description={user.role !== 'user'
					? 'Trusted people and admins never wait.'
					: draft.library_mode === 'own'
						? `${user.display_name}'s adds wait in Approvals.`
						: 'Applies on Own only.'}
				disabled={user.role !== 'user' || draft.library_mode !== 'own'}
				bind:checked={draft.adds_need_approval}
			/>
		{/snippet}
	</QueryBoundary>
</Card>
