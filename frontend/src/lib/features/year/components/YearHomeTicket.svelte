<!--
	Seasonal Year in Review ticket for Home's header (1 December - 15 January).
	Outside the window or after dismissal it renders nothing and leaves the
	years query disabled so Home makes no extra request.
-->
<script lang="ts">
	import { ArrowRight, X } from 'lucide-svelte';
	import { getYearReviewYearsQuery } from '$lib/features/year/queries/year.svelte';
	import {
		dismissYearTicket,
		isYearTicketDismissed,
		yearTicketTarget
	} from '$lib/features/year/state/season';
	import { authStore } from '$lib/stores/authStore.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	interface Props {
		/** Clock override for tests; defaults to the device clock. */
		now?: () => Date;
		/** Layout classes only (order, alignment, margin). */
		class?: string;
	}

	let { now = () => new Date(), class: className = '' }: Props = $props();

	const bars = `url("${withBasePath('/img/barcode.svg')}")`;

	const userId = $derived(authStore.user?.id ?? null);
	const target = $derived(yearTicketTarget(now()));
	const dismissToken = $derived(userId && target ? `${userId}:${target.year}` : null);
	let dismissedInSession = $state<string | null>(null);

	const dismissed = $derived(
		dismissToken !== null &&
			(dismissedInSession === dismissToken || isYearTicketDismissed(userId!, target!.year))
	);
	const active = $derived(target !== null && userId !== null && !dismissed);

	const yearsQuery = getYearReviewYearsQuery(() => active);

	const ready = $derived.by(() => {
		if (!active || !target) return false;
		const entry = yearsQuery.data?.years.find((item) => item.year === target.year);
		return entry !== undefined && entry.state !== 'too_few_plays';
	});

	function handleDismiss() {
		if (!userId || !target) return;
		dismissYearTicket(userId, target.year);
		dismissedInSession = `${userId}:${target.year}`;
	}
</script>

{#if ready && target}
	<div class="yr-ticket-wrap {className}">
		<div class="yr-ticket-stage">
			<a href={withBasePath(target.path)} class="yr-ticket">
				<span class="yr-ticket__year">{target.year}</span>
				<span class="yr-ticket__pill">New</span>
				<span class="yr-ticket__copy">Your year is ready</span>
				<span class="yr-ticket__foot">
					<span
						class="yr-ticket__bars"
						aria-hidden="true"
						style:mask-image={bars}
						style:-webkit-mask-image={bars}
					></span>
					<span class="yr-ticket__open">
						Open
						<ArrowRight class="size-3" aria-hidden="true" />
					</span>
				</span>
			</a>
			<IconButton
				size="xs"
				variant="ghost"
				icon={X}
				label="Dismiss {target.year} year in review"
				class="yr-ticket__dismiss"
				onclick={handleDismiss}
			/>
		</div>
	</div>
{/if}

<style>
	.yr-ticket-wrap {
		position: relative;
		isolation: isolate;
		width: 100%;
	}

	.yr-ticket-stage {
		position: relative;
		z-index: 1;
	}

	.yr-ticket {
		display: grid;
		grid-template-columns: auto auto minmax(0, 1fr);
		grid-template-rows: auto auto;
		align-items: center;
		column-gap: 0.5rem;
		row-gap: 0.1875rem;
		padding: 0.625rem 3.5rem 0.625rem 0.75rem;
		border: 1.5px solid var(--dn-action-edge);
		border-radius: 0.25rem;
		background-color: var(--dn-paper);
		color: var(--dn-paper-content);
		text-decoration: none;
		box-shadow: 0 8px 18px -12px rgb(0 0 0 / 0.55);
	}

	:global([data-theme='light']) .yr-ticket {
		box-shadow: 0 8px 18px -12px color-mix(in oklab, var(--dn-paper-content) 30%, transparent);
	}

	.yr-ticket__year {
		grid-column: 1;
		grid-row: 1 / 3;
		margin-right: 0.25rem;
		font-family: var(--font-display);
		font-size: 1.875rem;
		line-height: 0.88;
		letter-spacing: -0.02em;
		font-synthesis: none;
	}

	.yr-ticket__pill {
		grid-column: 2;
		grid-row: 1;
		justify-self: start;
		padding: 0.125rem 0.3125rem;
		border: 1px solid var(--dn-action-edge);
		border-radius: 2px;
		background-color: var(--dn-action);
		color: var(--dn-action-content);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		line-height: 1;
		letter-spacing: 0.06em;
		text-transform: uppercase;
	}

	.yr-ticket__copy {
		grid-column: 3;
		grid-row: 1;
		min-width: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		white-space: nowrap;
	}

	.yr-ticket__foot {
		grid-column: 2 / 4;
		grid-row: 2;
		display: flex;
		align-items: center;
	}

	.yr-ticket__bars {
		display: none;
		width: 3.5rem;
		height: 0.8125rem;
		flex-shrink: 0;
		background-color: currentColor;
		mask-size: 100% 100%;
		mask-repeat: no-repeat;
		-webkit-mask-size: 100% 100%;
		-webkit-mask-repeat: no-repeat;
	}

	.yr-ticket__open {
		display: inline-flex;
		align-items: center;
		gap: 0.25rem;
		color: var(--dn-paper-content);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		white-space: nowrap;
	}

	:global([data-theme='light']) .yr-ticket__open {
		color: var(--dn-action-edge);
	}

	:global([data-theme='midnight']) .yr-ticket__open {
		color: var(--dn-action);
	}

	.yr-ticket-stage :global(.yr-ticket__dismiss) {
		position: absolute;
		top: 50%;
		right: 0.5rem;
		z-index: 2;
		transform: translateY(-50%);
		width: 2rem;
		height: 2rem;
		min-height: 2rem;
		padding: 0;
		border: 1px solid var(--dn-paper-border);
		color: var(--dn-paper-content);
		--btn-fg: var(--dn-paper-content);
	}

	.yr-ticket-stage :global(.yr-ticket__dismiss:hover),
	.yr-ticket-stage :global(.yr-ticket__dismiss:focus-visible) {
		border-color: var(--dn-paper-content);
		background-color: color-mix(in oklab, var(--dn-paper-content) 10%, transparent);
		color: var(--dn-paper-content);
		--btn-fg: var(--dn-paper-content);
	}

	@media (min-width: 768px) {
		.yr-ticket-wrap {
			width: auto;
			flex-shrink: 0;
		}

		.yr-ticket-stage {
			rotate: 2deg;
			translate: 0 0;
			transition:
				rotate 160ms ease,
				translate 160ms ease;
		}

		.yr-ticket-wrap:hover .yr-ticket-stage,
		.yr-ticket-wrap:focus-within .yr-ticket-stage {
			rotate: 0deg;
			translate: 0 -1px;
		}

		.yr-ticket {
			width: 13.5rem;
			grid-template-columns: auto minmax(0, 1fr);
			grid-template-rows: auto auto auto;
			column-gap: 0.4375rem;
			row-gap: 0.25rem;
			padding: 0.6875rem 0.8125rem 0.625rem;
			box-shadow: 0 10px 22px -12px rgb(0 0 0 / 0.65);
		}

		.yr-ticket__year {
			grid-column: 1;
			grid-row: 1;
			margin-right: 0;
			font-size: 2.125rem;
		}

		.yr-ticket__pill {
			grid-column: 2;
			grid-row: 1;
			align-self: center;
			margin-right: 2rem;
		}

		.yr-ticket__copy {
			grid-column: 1 / 3;
			grid-row: 2;
		}

		.yr-ticket__foot {
			grid-column: 1 / 3;
			grid-row: 3;
			justify-content: space-between;
			align-items: flex-end;
			gap: 0.5rem;
			margin-top: 0.1875rem;
			padding-top: 0.4375rem;
			border-top: 1px dashed var(--dn-paper-border);
		}

		.yr-ticket__bars {
			display: block;
		}

		.yr-ticket-stage :global(.yr-ticket__dismiss) {
			top: 0.375rem;
			right: 0.375rem;
			transform: none;
			width: 1.75rem;
			height: 1.75rem;
			min-height: 1.75rem;
		}
	}

	@media (pointer: coarse) {
		.yr-ticket-stage :global(.yr-ticket__dismiss) {
			width: 2.75rem;
			height: 2.75rem;
			min-height: 2.75rem;
		}
	}

	@media (min-width: 768px) and (pointer: coarse) {
		.yr-ticket__pill {
			margin-right: 2.75rem;
		}
	}
</style>
