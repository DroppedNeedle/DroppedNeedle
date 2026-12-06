<!--
	The card's code: one HTML file, its CSS and JS inside, in the HTML
	editor (loaded on first use, beside the sheet, never on Home). Its size
	against the 64 KB cap, Run (Cmd+Enter or Ctrl+Enter in the editor),
	Replace from paste, and the dn calls folded under the editor in a
	wrapping reference list that never widens the pane. Lines the linter
	flags are marked in the gutter.
-->
<script lang="ts">
	import { ClipboardPaste, Play } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import CodeField from '$lib/ui/CodeField.svelte';
	import { OVER_EDITOR_LINE } from './copy';
	import { CARD_MAX_BYTES, cardBytes, lintCardCode, sizeReadout } from './paste';

	interface Props {
		value: string;
		onrun: () => void;
		onreplace: () => void;
	}

	let { value = $bindable(), onrun, onreplace }: Props = $props();

	const bytes = $derived(cardBytes(value));
	const over = $derived(bytes > CARD_MAX_BYTES);
	const problems = (text: string) => lintCardCode(text);
	const mac = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform);

	const SDK_ITEMS: readonly { call: string; note: string }[] = [
		{ call: 'dn.read(id, params)', note: 'Read data named in "reads"' },
		{ call: 'dn.feed(slug)', note: 'Admin named feed listed in "feeds"' },
		{
			call: 'dn.plugin.get(plugin, path)',
			note: 'Also .post and .delete; listed in "plugins"'
		},
		{ call: 'dn.player.state', note: 'Now playing state; needs "player.now" in "reads"' },
		{
			call: 'dn.player.play(ref)',
			note: 'Also .queue(ref), .toggle(), .next(), .previous()'
		},
		{ call: 'dn.open(path)', note: 'Open an in-app page; needs "open" in "does"' },
		{ call: 'dn.favorite(ref, on)', note: 'Needs "favorite" in "does"' },
		{ call: 'dn.rate(ref, stars)', note: '0 to 5 stars; needs "rate" in "does"' },
		{
			call: 'dn.storage.get(key)',
			note: 'Also .set, .delete, .list, .clear; needs "storage": true'
		},
		{ call: 'dn.cover(ref, { size: 250 })', note: 'Returns a blob: URL for an <img>, or null' },
		{ call: 'dn.size', note: '{ width, rows, look, w, h, phone }' },
		{ call: 'dn.theme', note: '{ name, surface, reduced_motion }' },
		{ call: 'dn.spot / dn.settings', note: "This spot's id and configured setting values" },
		{ call: "dn.on('visibility', fn)", note: "Also 'size', 'theme', 'player'" },
		{ call: 'dn.log(...)', note: 'Write a line to the Console tab' }
	];
</script>

<div class="dn-code-source">
	<div class="dn-code-source__bar">
		<span class="dn-code-source__size" class:is-over={over}>{sizeReadout(bytes)}</span>
		<span class="dn-code-source__grow"></span>
		<Button variant="outline" size="sm" icon={ClipboardPaste} onclick={onreplace}>
			Replace from paste
		</Button>
		<Button
			variant="neutral"
			size="sm"
			icon={Play}
			aria-keyshortcuts="Meta+Enter Control+Enter"
			onclick={onrun}
		>
			Run <span class="dn-code-source__key">{mac ? 'Cmd' : 'Ctrl'}+Enter</span>
		</Button>
	</div>
	<CodeField
		label="Card code"
		language="html"
		bind:value
		{problems}
		{onrun}
		error={over ? OVER_EDITOR_LINE : null}
	/>
	<details class="dn-code-source__sheet">
		<summary>SDK cheat sheet</summary>
		<div class="dn-code-source__sheet-body">
			<dl class="dn-code-source__list">
				{#each SDK_ITEMS as item (item.call)}
					<div class="dn-code-source__row">
						<dt><code>{item.call}</code></dt>
						<dd>{item.note}</dd>
					</div>
				{/each}
			</dl>
			<div class="dn-code-source__notes">
				<p>
					A ref is <code>{'{ kind, id }'}</code>. Actions run only inside a click in the card.
				</p>
				<p>
					Tokens: <code>var(--color-base-content)</code>, <code>var(--dn-muted)</code>,
					<code>var(--dn-title)</code>, <code>var(--dn-line)</code>
				</p>
				<p>
					Classes: <code>.dn-kicker</code> <code>.dn-title</code> <code>.dn-figure</code>
					<code>.dn-cover</code> <code>.dn-chip</code> <code>.dn-btn</code>
					<code>.dn-btn--play</code>
				</p>
			</div>
		</div>
	</details>
</div>

<style>
	.dn-code-source {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.625rem;
		min-width: 0;
		--dn-code-min-height: 16rem;
		--dn-code-max-height: 26rem;
	}
	@media (min-width: 1024px) {
		.dn-code-source {
			--dn-code-min-height: 18rem;
			--dn-code-max-height: min(46dvh, 30rem);
		}
	}
	.dn-code-source__bar {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
		min-width: 0;
	}
	.dn-code-source__grow {
		flex: 1 1 auto;
	}
	.dn-code-source__size {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-code-source__size.is-over {
		color: var(--color-error);
	}
	.dn-code-source__key {
		margin-left: 0.25rem;
		padding: 0 0.25rem;
		border: 1px solid var(--dn-line);
		border-radius: 0.25rem;
		font-family: var(--font-mono);
		font-size: 0.625rem;
		font-weight: 400;
		color: var(--dn-muted);
	}
	.dn-code-source__sheet {
		min-width: 0;
		max-width: 100%;
		overflow: hidden;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field, 0.5rem);
		background: var(--color-base-200);
	}
	.dn-code-source__sheet summary {
		padding: 0.5rem 0.75rem;
		cursor: pointer;
		font-size: 0.8125rem;
		font-weight: 600;
		color: var(--dn-muted);
		user-select: none;
		border-radius: calc(var(--radius-field, 0.5rem) - 1px);
	}
	.dn-code-source__sheet summary:hover {
		color: var(--color-base-content);
	}
	.dn-code-source__sheet summary:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}
	.dn-code-source__sheet-body {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.625rem;
		padding: 0.625rem 0.75rem 0.75rem;
		border-top: 1px solid var(--dn-line);
		min-width: 0;
	}
	.dn-code-source__list {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.375rem;
		margin: 0;
		min-width: 0;
	}
	.dn-code-source__row {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.125rem 0.75rem;
		min-width: 0;
		font-size: 0.75rem;
		line-height: 1.45;
	}
	@media (min-width: 640px) {
		.dn-code-source__row {
			grid-template-columns: minmax(0, 13.5rem) minmax(0, 1fr);
			align-items: baseline;
		}
	}
	.dn-code-source__row dt,
	.dn-code-source__row dd {
		margin: 0;
		min-width: 0;
		overflow-wrap: anywhere;
	}
	.dn-code-source__row dt code,
	.dn-code-source__notes code {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		color: var(--color-base-content);
	}
	.dn-code-source__row dd {
		color: var(--dn-muted);
	}
	.dn-code-source__notes {
		display: grid;
		gap: 0.25rem;
		padding-top: 0.5rem;
		border-top: 1px solid var(--dn-line);
		font-size: 0.75rem;
		line-height: 1.45;
		color: var(--dn-muted);
	}
	.dn-code-source__notes p {
		margin: 0;
		overflow-wrap: anywhere;
	}
</style>
