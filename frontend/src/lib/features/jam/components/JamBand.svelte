<!--
	The Jam over the queue in the player's drawer. Out of a Jam it holds the
	invites to answer and "Invite", which makes the queue a Jam. In one it
	names the Jam and its people, and holds members' songs that wait for the
	host's OK: the host lets each in or takes it out, renames the Jam,
	switches approval, invites, removes people and ends it. A member listens
	along on this device or not, and leaves.
-->
<script lang="ts">
	import { Check, LogOut, Settings, UserPlus, X } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { jamSession, libraryTrackIds } from '$lib/features/player/state/jamSession.svelte';
	import {
		createDecideJamSongMutation,
		createEndJamMutation,
		createJamSettingsMutation,
		createJoinJamMutation,
		createLeaveJamMutation,
		createRemoveJamMemberMutation,
		getMyJamQuery
	} from '$lib/features/jam/queries/jam.svelte';
	import InviteSheet from '$lib/features/jam/components/InviteSheet.svelte';

	const mine = getMyJamQuery();
	const join = createJoinJamMutation();
	const leave = createLeaveJamMutation();
	const end = createEndJamMutation();
	const removeMember = createRemoveJamMemberMutation();
	const saveSettings = createJamSettingsMutation();
	const decide = createDecideJamSongMutation();

	let inviting = $state(false);
	let ending = $state(false);
	let editing = $state(false);
	let name = $state('');
	let approves = $state(true);
	let steer = $state(false);

	const jam = $derived(jamSession.view);
	const invites = $derived(jam ? [] : (mine.data?.invites ?? []));
	const canStart = $derived(libraryTrackIds(playerStore.queue).length > 0);

	function openSettings() {
		if (!jam) return;
		name = jam.name;
		approves = jam.approval === 'host_approves';
		steer = jam.members_control;
		editing = !editing;
	}

	function failed(what: string) {
		return () => toastStore.notify(`Couldn't ${what}`, 'error');
	}

	function save() {
		if (!jam) return;
		saveSettings.mutate(
			{
				jamId: jam.id,
				name: name.trim(),
				approval: approves ? 'host_approves' : 'direct',
				membersControl: steer
			},
			{ onSuccess: () => (editing = false), onError: failed('save the Jam') }
		);
	}
</script>

{#if jam}
	<section class="dn-jam" aria-label="Jam">
		<div class="flex items-start gap-2">
			<div class="min-w-0 flex-1">
				<p class="truncate font-semibold">{jam.name}</p>
				<p class="text-xs text-muted">
					{jam.you_host
						? 'You host. Your device plays it.'
						: `${jam.host.display_name}'s device plays it.`}
				</p>
			</div>
			{#if jam.you_host}
				<IconButton
					size="sm"
					icon={UserPlus}
					label="Invite people"
					onclick={() => (inviting = true)}
				/>
				<IconButton
					size="sm"
					icon={Settings}
					label="Jam settings"
					active={editing}
					aria-pressed={editing}
					onclick={openSettings}
				/>
				<Button variant="danger-ghost" size="sm" onclick={() => (ending = true)}>End</Button>
			{:else}
				<Button
					size="sm"
					icon={LogOut}
					loading={leave.isPending}
					onclick={() => leave.mutate(jam.id, { onError: failed('leave the Jam') })}
				>
					Leave
				</Button>
			{/if}
		</div>

		{#if !jam.you_host}
			<ToggleRow
				label="Listen along"
				description="Play the Jam on this device, in time with {jam.host.display_name}'s."
				bind:checked={() => jamSession.listening, (on) => void jamSession.setListening(on)}
			/>
		{/if}

		<ul class="flex flex-wrap gap-1.5" aria-label="People">
			<li><StatusChip size="xs">{jam.host.display_name} · host</StatusChip></li>
			{#each jam.members as member (member.user_id)}
				<li class="inline-flex items-center gap-0.5">
					<StatusChip size="xs">
						{member.display_name}{member.state === 'invited' ? ' · invited' : ''}
					</StatusChip>
					{#if jam.you_host}
						<IconButton
							size="xs"
							icon={X}
							label="Remove {member.display_name}"
							onclick={() =>
								removeMember.mutate(
									{ jamId: jam.id, userId: member.user_id },
									{ onError: failed('remove them') }
								)}
						/>
					{/if}
				</li>
			{/each}
		</ul>

		{#if editing}
			<div class="flex flex-col gap-2">
				<Input label="Name" bind:value={name} class="w-full" />
				<ToggleRow
					label="Host approves songs"
					description="Members' songs wait for your OK before they join the queue."
					bind:checked={approves}
				/>
				<ToggleRow
					label="Members skip and move songs"
					description="Members can skip, seek and reorder what your device plays."
					bind:checked={steer}
				/>
				<div class="flex justify-end">
					<Button
						variant="primary"
						size="sm"
						loading={saveSettings.isPending}
						disabled={!name.trim()}
						onclick={save}
					>
						Save
					</Button>
				</div>
			</div>
		{/if}

		{#if jamSession.waiting.length > 0}
			<div class="flex flex-col gap-1">
				<p class="dn-jam-label">{jam.you_host ? 'Waiting for your OK' : 'Waiting for the host'}</p>
				<!-- a few rows, then it scrolls, so the queue stays in view on a phone -->
				<div class="flex max-h-32 flex-col gap-1 overflow-y-auto">
					{#each jamSession.waiting as song (song.item_id)}
						{@const by = jamSession.addedBy(song.item_id)}
						<div class="flex items-center gap-2 text-sm">
							<span class="min-w-0 flex-1 truncate">
								{song.title}<span class="text-xs text-muted">
									{` · ${song.artist ?? song.album}${by ? ` · ${by}` : ''}`}
								</span>
							</span>
							{#if jam.you_host}
								<IconButton
									size="xs"
									icon={Check}
									label="Let {song.title} in"
									onclick={() =>
										decide.mutate(
											{ jamId: jam.id, itemId: song.item_id, approve: true },
											{ onError: failed('let it in') }
										)}
								/>
							{/if}
							{#if jamSession.mayRemove(song.item_id)}
								<IconButton
									size="xs"
									variant="danger-ghost"
									icon={X}
									label="Take {song.title} out"
									onclick={() =>
										decide.mutate(
											{ jamId: jam.id, itemId: song.item_id, approve: false },
											{ onError: failed('take it out') }
										)}
								/>
							{/if}
						</div>
					{/each}
				</div>
			</div>
		{/if}
	</section>

	<ConfirmDialog
		bind:open={ending}
		title="End the Jam?"
		message="Everyone leaves it. You keep the queue as it is."
		confirmLabel="End Jam"
		tone="warning"
		pending={end.isPending}
		onconfirm={() => end.mutateAsync(jam.id).then(() => (ending = false), failed('end the Jam'))}
	/>
{:else}
	{#each invites as invite (invite.jam_id)}
		<section class="dn-jam" aria-label="Invite">
			<p class="text-sm">
				<span class="font-semibold">{invite.host_name}</span> invited you to {invite.name}.
			</p>
			<div class="flex justify-end gap-2">
				<Button
					size="sm"
					disabled={join.isPending}
					onclick={() => leave.mutate(invite.jam_id, { onError: failed('turn it down') })}
				>
					Not now
				</Button>
				<Button
					variant="primary"
					size="sm"
					loading={join.isPending}
					onclick={() => join.mutate(invite.jam_id, { onError: failed('join the Jam') })}
				>
					Join
				</Button>
			</div>
		</section>
	{/each}
	{#if canStart}
		<div class="flex justify-end px-4 pt-2">
			<Button size="sm" icon={UserPlus} onclick={() => (inviting = true)}>Invite</Button>
		</div>
	{/if}
{/if}

<InviteSheet bind:open={inviting} />

<style>
	.dn-jam {
		display: flex;
		flex-direction: column;
		gap: 0.625rem;
		margin: 0.75rem 0.75rem 0;
		padding: 0.75rem;
		border: 2px solid var(--dn-title);
		border-radius: var(--radius-box);
	}
	.dn-jam-label {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 700;
		letter-spacing: 0.24em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
</style>
