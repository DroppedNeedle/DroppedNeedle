<!--
	The row under a settings form: an optional Test button, a status line,
	Discard and Save. Save is live only while there are unsaved changes.
	Replaces the per-tab Save and Test buttons, their spinners and the mix of
	inline alerts and toasts that report the result. When `sticky` is on
	(default), the bar pins to the foot of the scroll view while `dirty` is
	true, clearing the phone bottom bar and the player bar; a container with
	its own scroll area may set `--dn-savebar-bottom` to pin to its own foot.
	The pinned bar is a solid surface one tone above the page with a 1px
	edge, never see-through. `tone="warning"` gives the Save button and pinned border an
	amber edge for changes that widen file writes. `joined`: the form is one
	of a Settings page's, whose own bar saves it, so this keeps only Test and
	its result.
-->
<script lang="ts">
	import { CircleCheck, CircleX, Info } from 'lucide-svelte';
	import AsyncButton from './AsyncButton.svelte';
	import Button from './Button.svelte';

	interface Status {
		tone: 'success' | 'error' | 'info';
		message: string;
	}

	interface Props {
		onsave: () => unknown;
		/** Leave unset on a form that does not track changes: Save stays live. */
		dirty?: boolean;
		saving?: boolean;
		/** Blocks Save and Test, e.g. while a required field is empty. */
		disabled?: boolean;
		saveLabel?: string;
		/** Primary acid save action by default, or amber warning for widening write rules. */
		tone?: 'primary' | 'warning';
		/** Pins the bar to the foot of the scroll view while there are unsaved changes. */
		sticky?: boolean;
		ondiscard?: () => void;
		/** "Cancel" where discarding also takes back what the page shows, such as a preview. */
		discardLabel?: string;
		ontest?: () => unknown;
		testing?: boolean;
		testLabel?: string;
		/** The last save or test result. */
		status?: Status | null;
		/** The page's bar saves this form; only Test and its result show here. */
		joined?: boolean;
	}

	let {
		onsave,
		dirty = true,
		saving = false,
		disabled = false,
		saveLabel = 'Save',
		tone = 'primary',
		sticky = true,
		ondiscard,
		discardLabel = 'Discard',
		ontest,
		testing = false,
		testLabel = 'Test',
		status = null,
		joined = false
	}: Props = $props();

	const tones = { success: 'text-success', error: 'text-error', info: 'text-muted' };
</script>

{#if joined}
	{#if ontest}
		<div class="flex min-w-0 items-center gap-3">
			<AsyncButton size="sm" onclick={ontest} pending={testing} {disabled}>
				{testLabel}
			</AsyncButton>
			<p class="min-w-0 flex-1 text-sm {status ? tones[status.tone] : ''}" role="status">
				{status?.message ?? ''}
			</p>
		</div>
	{/if}
{:else}
	<div
		class="dn-savebar flex flex-col items-stretch gap-2.5 sm:flex-row sm:items-center sm:justify-between sm:gap-3"
		data-dirty={dirty || undefined}
		data-sticky={sticky || undefined}
		data-tone={tone}
	>
		<div class="min-w-0 flex-1 items-center gap-3 {!status && !ontest ? 'hidden sm:flex' : 'flex'}">
			{#if ontest}
				<AsyncButton size="sm" onclick={ontest} pending={testing} {disabled}>
					{testLabel}
				</AsyncButton>
			{/if}
			<p
				class="flex min-w-0 flex-1 items-start gap-1.5 text-sm sm:items-center {status
					? tones[status.tone]
					: ''}"
				role="status"
			>
				{#if status}
					{#if status.tone === 'success'}
						<CircleCheck class="mt-0.5 size-4 shrink-0 sm:mt-0" aria-hidden="true" />
					{:else if status.tone === 'error'}
						<CircleX class="mt-0.5 size-4 shrink-0 sm:mt-0" aria-hidden="true" />
					{:else}
						<Info class="mt-0.5 size-4 shrink-0 sm:mt-0" aria-hidden="true" />
					{/if}
					<span class="min-w-0">{status.message}</span>
				{/if}
			</p>
		</div>
		<div class="flex shrink-0 flex-wrap items-center justify-end gap-2">
			{#if ondiscard && dirty}
				<Button variant="ghost" size="sm" onclick={ondiscard} disabled={saving}>
					{discardLabel}
				</Button>
			{/if}
			<AsyncButton
				variant={tone}
				size="sm"
				onclick={onsave}
				pending={saving}
				disabled={disabled || !dirty}
			>
				{saveLabel}
			</AsyncButton>
		</div>
	</div>
{/if}

<style>
	.dn-savebar[data-sticky][data-dirty] {
		position: sticky;
		bottom: var(--dn-savebar-bottom, calc(var(--ms-bottom-nav-offset, 0px) + 0.75rem));
		/* sits above page content, below Popover (30), Player (56) and BottomNav (60) */
		z-index: 20;
		padding: 0.625rem 0.75rem;
		border: 1px solid var(--dn-action-edge);
		border-radius: 0.625rem;
		background-color: var(--color-base-200);
	}
	.dn-savebar[data-sticky][data-dirty][data-tone='warning'] {
		border-color: var(--color-warning);
	}
	:global(.droppedneedle-player-visible) .dn-savebar[data-sticky][data-dirty] {
		bottom: var(
			--dn-savebar-bottom,
			calc(
				var(--ms-bottom-nav-offset, 0px) + var(--ms-player-height, 0px) +
					var(--ms-player-tabs-height, 1.5rem) + 0.5rem
			)
		);
	}
	@media (forced-colors: active) {
		.dn-savebar[data-sticky][data-dirty],
		.dn-savebar[data-sticky][data-dirty][data-tone='warning'] {
			border-color: CanvasText;
		}
	}
</style>
