<!--
	The card's code: one HTML file, its CSS and JS inside, in the HTML
	editor (loaded on first use, beside the sheet, never on Home). Its size
	against the 64 KB cap, Run (Cmd+Enter or Ctrl+Enter in the editor),
	Replace from paste, and the dn calls folded under the editor. Lines the
	linter flags are marked in the gutter.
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

	const CHEAT_SHEET = [
		'dn.read(id, params)           a read named in "reads"',
		'dn.feed(slug)                 an admin\'s named feed, named in "feeds"',
		'dn.plugin.get(plugin, path)   also .post and .delete, named in "plugins"',
		'dn.player.state               what plays now, with "player.now" in "reads"',
		'dn.player.play(ref)           also .queue(ref), .toggle(), .next(), .previous()',
		'dn.open(path)                 an in-app page, "open" in "does"',
		'dn.favorite(ref, on)          "favorite" in "does"',
		'dn.rate(ref, stars)           0 to 5, "rate" in "does"',
		'dn.storage.get(key)           also .set, .delete, .list, .clear; "storage": true',
		'dn.cover(ref, { size: 250 })  a blob: URL for an <img>, or null',
		'dn.size                       { width, rows, look, w, h, phone }',
		'dn.theme                      { name, surface, reduced_motion }',
		"dn.spot                       this spot's id; dn.settings its values",
		"dn.on('visibility', fn)       also 'size', 'theme', 'player'",
		'dn.log(...)                   a line in the Console',
		'',
		'A ref is { kind, id }. Actions run only inside a click in the card.',
		'Colours: var(--color-base-content), var(--dn-muted), var(--dn-title) ...',
		'Classes: .dn-kicker .dn-title .dn-figure .dn-cover .dn-chip .dn-btn .dn-btn--play'
	].join('\n');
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
		<pre>{CHEAT_SHEET}</pre>
	</details>
</div>

<style>
	.dn-code-source {
		display: grid;
		gap: 0.5rem;
		min-width: 0;
	}
	.dn-code-source__bar {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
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
	.dn-code-source__sheet summary {
		cursor: pointer;
		font-size: 0.8125rem;
		color: var(--dn-muted);
	}
	.dn-code-source__sheet pre {
		margin: 0.5rem 0 0;
		padding: 0.625rem 0.75rem;
		overflow-x: auto;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field, 0.5rem);
		background: var(--color-base-200);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		line-height: 1.5;
		white-space: pre;
	}
</style>
