<!--
	The counter: one bounded mat holding the pick on the left, the week's
	bin on the right and the front rail (the listening post and the receipt)
	along its foot. It keeps its height in every state. The slip after an
	answer comes right after the pick in reading order, so its buttons
	follow the pick's, and lies over the receipt. On a phone the parts
	stack: the pick, the receipt, the post, then the bin.
-->
<script lang="ts">
	import type { Snippet } from 'svelte';
	import Panel from '$lib/ui/Panel.svelte';

	interface Props {
		label: string;
		pick: Snippet;
		slip: Snippet;
		bin: Snippet;
		post: Snippet;
		receipt: Snippet;
	}

	let { label, pick, slip, bin, post, receipt }: Props = $props();
</script>

<Panel look="mat" padding="md" as="section" class="dn-counter" aria-label={label}>
	<div class="dn-counter__grid">
		<div class="dn-counter__pick">{@render pick()}</div>
		<div class="dn-counter__slip">{@render slip()}</div>
		<div class="dn-counter__bin">{@render bin()}</div>
		<div class="dn-counter__post">{@render post()}</div>
		<div class="dn-counter__receipt">{@render receipt()}</div>
	</div>
</Panel>

<style>
	:global(.dn-counter) {
		container-type: inline-size;
		border-radius: 22px;
	}
	.dn-counter__grid {
		display: grid;
		grid-template-columns: minmax(24rem, 1.15fr) minmax(0, 1fr) minmax(18rem, 22.25rem);
		grid-template-areas:
			'pick pick bin'
			'post receipt receipt';
		gap: 1rem 1.375rem;
	}
	.dn-counter__grid > div {
		position: relative;
		min-width: 0;
	}
	.dn-counter__pick {
		grid-area: pick;
	}
	.dn-counter__bin {
		grid-area: bin;
	}
	.dn-counter__post {
		grid-area: post;
		display: grid;
		align-self: center;
		height: 4.25rem;
	}
	.dn-counter__receipt {
		grid-area: receipt;
		display: grid;
		align-items: center;
		min-height: 4.25rem;
	}
	/* over the receipt's place in the grid */
	.dn-counter__slip {
		grid-area: receipt;
		z-index: 5;
		pointer-events: none;
	}
	.dn-counter__slip > :global(*) {
		pointer-events: auto;
	}

	/* Stack the bin below whenever the counter itself is narrower than 65rem
	   (e.g. 1280px with sidebar open), so PickCard keeps its horizontal layout
	   while 1440px sidebar-open and 1280px sidebar-collapsed keep 3 columns. */
	@container (max-width: 64.9375rem) {
		.dn-counter__grid {
			grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
			grid-template-areas:
				'pick pick'
				'post receipt'
				'bin bin';
		}
	}
	@container (max-width: 39.9375rem) {
		.dn-counter__grid {
			grid-template-columns: minmax(0, 1fr);
			grid-template-areas:
				'pick'
				'receipt'
				'post'
				'bin';
			gap: 0.75rem;
		}
		.dn-counter__post,
		.dn-counter__receipt {
			height: auto;
		}
	}
	@media (max-width: 639px) {
		:global(.dn-counter) {
			padding: 0.5rem !important;
			border-radius: 14px;
		}
	}
</style>
