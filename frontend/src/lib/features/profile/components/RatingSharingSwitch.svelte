<!--
	The person's switch for sharing ratings across copies, on Profile.
	Turning it on first reads how many recordings have copies rated
	differently and asks only when there are some; turning it off saves at
	once and keeps every copy's stars.
-->
<script lang="ts">
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import {
		createSetRatingSharingMutation,
		fetchRatingSharingConflicts,
		getRatingSharingQuery
	} from '../queries/ratingSharing.svelte';

	const sharingQuery = getRatingSharingQuery(() => authStore.isAuthenticated);
	const setSharing = createSetRatingSharingMutation();

	let checking = $state(false);
	let confirmOpen = $state(false);
	let conflictCount = $state(0);
	// Turning off shows off while it saves; turning on shows on while the
	// count is read, the dialog asks and the save runs. After that the
	// saved value shows, so a cancel or a failure flips it back.
	let turningOff = $state(false);
	const shown = $derived(
		checking || confirmOpen || (!turningOff && (sharingQuery.data?.enabled ?? false))
	);

	const message = $derived(
		`${conflictCount === 1 ? '1 recording has' : `${conflictCount} recordings have`} different ratings on different copies. Turning this on keeps the most recently rated score on every copy. Turning it off later keeps those ratings.`
	);

	function failed(): void {
		toastStore.show({ message: "Couldn't change rating sharing", type: 'error' });
	}

	async function save(enabled: boolean): Promise<void> {
		try {
			await setSharing.mutateAsync(enabled);
		} catch {
			failed();
		}
	}

	async function toggle(on: boolean): Promise<void> {
		if (!on) {
			turningOff = true;
			await save(false);
			turningOff = false;
			return;
		}
		checking = true;
		try {
			const conflicts = await fetchRatingSharingConflicts();
			if (conflicts === 0) {
				await save(true);
			} else {
				conflictCount = conflicts;
				confirmOpen = true;
			}
		} catch {
			failed();
		} finally {
			checking = false;
		}
	}
</script>

{#if sharingQuery.data}
	<ToggleRow
		label="Share ratings across copies"
		description="Keep your track ratings synced across verified copies of the same recording."
		disabled={checking || setSharing.isPending}
		bind:checked={() => shown, (on) => void toggle(on)}
	/>
{/if}

<ConfirmDialog
	bind:open={confirmOpen}
	title="Share ratings across copies?"
	{message}
	confirmLabel="Turn on sharing"
	onconfirm={() => save(true)}
/>
