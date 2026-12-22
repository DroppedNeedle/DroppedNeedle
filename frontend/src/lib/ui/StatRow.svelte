<!--
	A row of counts: each a big Anton number over a mono caps label, split by
	thin rules, one of them in the title colour where it is the count the row
	is about. Real counts only; a caller leaves out a count it does not
	have rather than show a zero it guessed. On a narrow screen the row keeps
	its columns, the numbers step down and a long label wraps under its
	number; with `phoneRows`, four counts form a 2x2 grid and longer rows go
	into rows of three on a phone instead, so every label reads whole. A count
	with an `href` is a link to where those items are listed: the whole cell is
	the target and the number is underlined.
-->
<script lang="ts" module>
	export interface Stat {
		label: string;
		value: number | string;
		/** The number in the title colour: the one count the row is about. */
		accent?: boolean;
		/** Where the counted items are listed; the cell becomes one link. */
		href?: string;
	}
</script>

<script lang="ts">
	interface Props {
		stats: Stat[];
		/** What the counts are of, for screen readers. */
		label: string;
		/** On a phone, wrap into a 2x2 grid for four counts or rows of three for more. */
		phoneRows?: boolean;
		/** Layout only: margin, alignment. */
		class?: string;
	}

	let { stats, label, phoneRows = false, class: className = '' }: Props = $props();
</script>

{#if stats.length > 0}
	<dl
		class="dn-stats {className}"
		data-phone-rows={phoneRows ? (stats.length === 4 ? '2' : '3') : undefined}
		aria-label={label}
	>
		{#each stats as stat (stat.label)}
			<div class="dn-stats__item">
				<dt class="dn-stats__label">{stat.label}</dt>
				<dd class="dn-stats__value" data-accent={stat.accent ? '' : undefined}>
					{#if stat.href}
						<a class="dn-stats__link" href={stat.href} aria-label="{stat.value} {stat.label}">
							{stat.value}
						</a>
					{:else}
						{stat.value}
					{/if}
				</dd>
			</div>
		{/each}
	</dl>
{/if}

<style>
	.dn-stats {
		display: grid;
		grid-auto-flow: column;
		grid-auto-columns: minmax(0, 1fr);
	}

	.dn-stats__item {
		position: relative;
		display: flex;
		flex-direction: column-reverse;
		justify-content: flex-end;
		gap: 0.375rem;
		min-width: 0;
		padding-inline: 0.875rem;
		border-left: 1px solid var(--dn-line);
	}
	.dn-stats__item:first-child {
		border-left: 0;
		padding-left: 0;
	}

	.dn-stats__value {
		font-family: var(--font-display);
		font-size: 1.75rem;
		line-height: 1;
		letter-spacing: 0.01em;
		color: var(--color-base-content);
		font-variant-numeric: tabular-nums;
		font-synthesis: none;
	}

	.dn-stats__value[data-accent] {
		color: var(--color-title);
	}

	.dn-stats__link {
		color: inherit;
		text-decoration: underline;
		text-decoration-thickness: 1px;
		text-underline-offset: 0.18em;
		text-decoration-color: var(--dn-edge);
	}
	.dn-stats__link:hover {
		text-decoration-color: currentColor;
	}
	/* the whole cell, label included, is the link's target */
	.dn-stats__link::after {
		content: '';
		position: absolute;
		inset: -0.25rem 0;
		border-radius: var(--radius-field);
	}
	.dn-stats__link:focus-visible {
		outline: none;
	}
	.dn-stats__link:focus-visible::after {
		outline: 2px solid var(--color-focus);
		outline-offset: 2px;
	}

	.dn-stats__label {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		letter-spacing: 0.12em;
		text-transform: uppercase;
		white-space: nowrap;
		color: var(--color-base-content);
	}

	@media (max-width: 639px) {
		/* a long label wraps under its number rather than run into the next count */
		.dn-stats__label {
			white-space: normal;
		}
		.dn-stats[data-phone-rows] {
			grid-auto-flow: row;
			grid-template-columns: repeat(3, minmax(0, 1fr));
			row-gap: 1rem;
		}
		.dn-stats[data-phone-rows='3'] .dn-stats__item:nth-child(3n + 1) {
			border-left: 0;
			padding-left: 0;
		}
		.dn-stats[data-phone-rows='2'] {
			grid-template-columns: repeat(2, minmax(0, 1fr));
		}
		.dn-stats[data-phone-rows='2'] .dn-stats__item:nth-child(2n + 1) {
			border-left: 0;
			padding-left: 0;
		}
	}

	@media (min-width: 1024px) {
		.dn-stats {
			grid-auto-columns: auto;
		}
		.dn-stats__item {
			padding-inline: 1.5rem;
		}
		.dn-stats__value {
			font-size: 2rem;
		}
	}
</style>
