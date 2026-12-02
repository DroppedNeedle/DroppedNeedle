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
		<div class="yr-ticket-glow" aria-hidden="true"></div>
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
	@keyframes yr-ticket-float {
		0%,
		100% {
			translate: 0 0;
			rotate: 2.5deg;
		}
		50% {
			translate: 0 -6px;
			rotate: 1.4deg;
		}
	}

	@keyframes yr-ticket-glow-breathe {
		0%,
		100% {
			opacity: 0.62;
			transform: scale(0.96);
		}
		50% {
			opacity: 0.95;
			transform: scale(1.06);
		}
	}

	@keyframes yr-ticket-strip-glow {
		0%,
		100% {
			opacity: 0.5;
		}
		50% {
			opacity: 0.85;
		}
	}

	.yr-ticket-wrap {
		position: relative;
		isolation: isolate;
		width: 100%;
	}

	.yr-ticket-glow {
		position: absolute;
		inset: -0.375rem;
		z-index: 0;
		border-radius: 0.625rem;
		background: radial-gradient(
			ellipse at center,
			color-mix(in oklab, var(--dn-action) 55%, transparent) 0%,
			color-mix(in oklab, var(--dn-action) 20%, transparent) 52%,
			transparent 74%
		);
		filter: blur(10px);
		pointer-events: none;
		animation: yr-ticket-strip-glow 3.8s ease-in-out infinite;
	}

	:global([data-theme='light']) .yr-ticket-glow {
		background: radial-gradient(
			ellipse at center,
			color-mix(in oklab, var(--dn-action) 90%, transparent) 0%,
			color-mix(in oklab, var(--dn-action) 42%, transparent) 52%,
			transparent 76%
		);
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
		padding: 0.625rem 2.75rem 0.625rem 0.75rem;
		border: 1.5px solid var(--dn-action-edge);
		border-radius: 0.25rem;
		background-color: var(--dn-paper);
		color: var(--dn-paper-content);
		text-decoration: none;
		box-shadow: 0 0 16px -4px color-mix(in oklab, var(--dn-action) 45%, transparent);
	}

	:global([data-theme='light']) .yr-ticket {
		box-shadow:
			0 0 22px -2px color-mix(in oklab, var(--dn-action) 85%, transparent),
			0 10px 20px -10px color-mix(in oklab, var(--dn-paper-content) 35%, transparent);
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
		padding: 0.15rem 0.3125rem;
		border: 1px solid var(--dn-action-edge);
		border-radius: 2px;
		background-color: var(--dn-action);
		color: var(--dn-action-content);
		font-family: var(--font-mono);
		font-size: 0.5625rem;
		font-weight: 700;
		line-height: 1;
		letter-spacing: 0.12em;
		text-transform: uppercase;
	}

	.yr-ticket__copy {
		grid-column: 3;
		grid-row: 1;
		min-width: 0;
		font-family: var(--font-mono);
		font-size: 0.625rem;
		font-weight: 700;
		letter-spacing: 0.12em;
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
		font-size: 0.625rem;
		font-weight: 700;
		letter-spacing: 0.1em;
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
		width: 1.5rem;
		height: 1.5rem;
		min-height: 1.5rem;
		padding: 0;
		border: 1px solid color-mix(in oklab, var(--dn-paper-content) 28%, transparent);
		color: color-mix(in oklab, var(--dn-paper-content) 75%, transparent);
		--btn-fg: color-mix(in oklab, var(--dn-paper-content) 75%, transparent);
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

		.yr-ticket-glow {
			inset: -0.75rem -1rem;
			border-radius: 1.125rem;
			background: radial-gradient(
				ellipse at center,
				color-mix(in oklab, var(--dn-action) 58%, transparent) 0%,
				color-mix(in oklab, var(--dn-action) 22%, transparent) 48%,
				transparent 74%
			);
			filter: blur(14px);
			animation: yr-ticket-glow-breathe 3.8s ease-in-out infinite;
		}

		.yr-ticket-stage {
			rotate: 2.5deg;
			translate: 0 0;
			transition:
				rotate 200ms ease,
				translate 200ms ease;
		}

		.yr-ticket-wrap:not(:hover):not(:focus-within) .yr-ticket-stage {
			animation: yr-ticket-float 4.2s ease-in-out infinite;
		}

		.yr-ticket-wrap:hover .yr-ticket-stage,
		.yr-ticket-wrap:focus-within .yr-ticket-stage {
			rotate: 0deg;
			translate: 0 -4px;
		}

		.yr-ticket {
			width: 12rem;
			grid-template-columns: auto minmax(0, 1fr);
			grid-template-rows: auto auto auto;
			column-gap: 0.4375rem;
			row-gap: 0.25rem;
			padding: 0.6875rem 0.8125rem 0.625rem;
			box-shadow:
				0 0 22px -4px color-mix(in oklab, var(--dn-action) 48%, transparent),
				0 10px 24px -10px rgb(0 0 0 / 0.75);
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
			margin-right: 1.5rem;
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
			border-top: 1px dashed color-mix(in oklab, var(--dn-paper-content) 35%, transparent);
		}

		.yr-ticket__bars {
			display: block;
		}

		.yr-ticket-stage :global(.yr-ticket__dismiss) {
			top: 0.4375rem;
			right: 0.4375rem;
			transform: none;
			width: 1.375rem;
			height: 1.375rem;
			min-height: 1.375rem;
		}
	}

	@media (prefers-reduced-motion: reduce) {
		.yr-ticket-stage,
		.yr-ticket-glow {
			animation: none;
		}

		.yr-ticket-glow {
			opacity: 0.7;
		}
	}
</style>
