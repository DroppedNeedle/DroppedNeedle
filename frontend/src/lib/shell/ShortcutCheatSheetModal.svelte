<!--
	Printed liner-notes keyboard shortcut reference (`?`).
	Lazily loaded on first open so its copy, markup, and scoped styles stay out
	of Home's static bundle. Shows context-aware shortcuts for the active page
	at the top when available, followed by global Playback, role-gated Go To
	chords, and Search & Reference controls.
-->
<script lang="ts">
	import { page } from '$app/state';
	import type { NavViewer } from '$lib/shell/navItems';
	import {
		GLOBAL_SHORTCUTS,
		getGoToShortcuts,
		getPageShortcuts,
		type ShortcutItem
	} from '$lib/shell/shortcutCatalog';
	import Modal from '$lib/ui/Modal.svelte';
	import { withoutBasePath } from '$lib/utils/basePath';

	interface Props {
		open: boolean;
		viewer: NavViewer;
	}

	let { open = $bindable(false), viewer }: Props = $props();

	const currentPath = $derived(withoutBasePath(page.url.pathname));
	const pageContext = $derived(getPageShortcuts(currentPath));
	const goToItems = $derived(getGoToShortcuts(viewer));
</script>

{#snippet shortcutRow(item: ShortcutItem)}
	<li class="dn-shortcut-row">
		<span class="dn-shortcut-label">{item.label}</span>
		<span class="dn-shortcut-keys" aria-label={item.tokens.map((t) => t.text).join(' ')}>
			{#each item.tokens as token, idx (`${item.id}-${idx}`)}
				{#if token.kind === 'key'}
					<kbd class="dn-kbd">{token.text}</kbd>
				{:else}
					<span class="dn-shortcut-sep">{token.text}</span>
				{/if}
			{/each}
		</span>
	</li>
{/snippet}

<Modal
	bind:open
	paper
	size="lg"
	title="Keyboard shortcuts"
	description="Press ? or Esc to close. Shortcuts pause while typing or inside dialogs."
	closeButton
	focusTitle
>
	<div class="dn-shortcuts">
		{#if pageContext}
			<section class="dn-shortcut-context" aria-labelledby="shortcuts-this-page-heading">
				<div class="dn-shortcut-head dn-shortcut-head--box">
					<h3 id="shortcuts-this-page-heading" class="dn-shortcut-kicker">
						This page - {pageContext.label}
					</h3>
					{#if pageContext.hint}
						<span class="dn-shortcut-hint">{pageContext.hint}</span>
					{/if}
				</div>
				<ul class="dn-shortcut-grid">
					{#each pageContext.items as item (item.id)}
						{@render shortcutRow(item)}
					{/each}
				</ul>
			</section>
		{/if}

		<div class="dn-shortcut-cols">
			<section aria-labelledby="shortcuts-playback-heading">
				<div class="dn-shortcut-head">
					<h3 id="shortcuts-playback-heading" class="dn-shortcut-kicker">Playback</h3>
					<span class="dn-shortcut-hint">While playing</span>
				</div>
				<ul class="dn-shortcut-list">
					{#each GLOBAL_SHORTCUTS.playback as item (item.id)}
						{@render shortcutRow(item)}
					{/each}
				</ul>
			</section>

			<section aria-labelledby="shortcuts-goto-heading">
				<div class="dn-shortcut-head">
					<h3 id="shortcuts-goto-heading" class="dn-shortcut-kicker">Go to (G then ...)</h3>
					<span class="dn-shortcut-hint">1s window</span>
				</div>
				<ul class="dn-shortcut-list">
					{#each goToItems as item (item.id)}
						{@render shortcutRow(item)}
					{/each}
				</ul>
			</section>
		</div>

		<section class="dn-shortcut-foot" aria-labelledby="shortcuts-search-heading">
			<h3 id="shortcuts-search-heading" class="dn-shortcut-kicker dn-shortcut-kicker--foot">
				Search and reference
			</h3>
			<ul class="dn-shortcut-grid">
				{#each GLOBAL_SHORTCUTS.searchAndReference as item (item.id)}
					{@render shortcutRow(item)}
				{/each}
			</ul>
		</section>
	</div>
</Modal>

<style>
	.dn-shortcuts {
		display: flex;
		flex-direction: column;
		gap: 1.25rem;
		color: var(--dn-paper-content);
	}

	.dn-shortcut-context {
		padding: 0.875rem 1rem;
		border: 1px solid var(--dn-paper-border);
		border-radius: var(--radius-box);
		background: var(--dn-paper-white);
	}

	.dn-shortcut-cols {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 1.5rem;
	}

	.dn-shortcut-grid {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.25rem 1.5rem;
	}

	@media (min-width: 640px) {
		.dn-shortcut-cols,
		.dn-shortcut-grid {
			grid-template-columns: repeat(2, minmax(0, 1fr));
		}
	}

	.dn-shortcut-head {
		display: flex;
		flex-wrap: wrap;
		align-items: baseline;
		justify-content: space-between;
		gap: 0.25rem 0.75rem;
		margin-bottom: 0.5rem;
		padding-bottom: 0.375rem;
		border-bottom: 1px solid var(--dn-paper-border);
	}

	.dn-shortcut-head--box {
		margin-bottom: 0.625rem;
		padding-bottom: 0;
		border-bottom: 0;
	}

	.dn-shortcut-kicker {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.14em;
		text-transform: uppercase;
		color: var(--dn-paper-content);
	}

	.dn-shortcut-kicker--foot {
		margin-bottom: 0.5rem;
	}

	.dn-shortcut-hint {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		color: var(--dn-muted);
	}

	.dn-shortcut-list > :global(li + li) {
		border-top: 1px solid var(--dn-paper-border);
	}

	.dn-shortcut-foot {
		padding-top: 1rem;
		border-top: 1px solid var(--dn-paper-border);
	}

	.dn-shortcut-row {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.75rem;
		padding-block: 0.4375rem;
	}

	.dn-shortcut-label {
		min-width: 0;
		font-size: 0.875rem;
		color: var(--dn-paper-content);
	}

	.dn-shortcut-keys {
		display: inline-flex;
		flex-shrink: 0;
		flex-wrap: wrap;
		align-items: center;
		justify-content: flex-end;
		gap: 0.25rem;
	}

	.dn-shortcut-sep {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		color: var(--dn-muted);
	}

	/* Crisp mono liner-notes keycaps; AA+ contrast across Dark, Light, and Midnight paper. */
	.dn-kbd {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		min-width: 1.625rem;
		height: 1.625rem;
		padding-inline: 0.4375rem;
		border: 1px solid var(--dn-edge);
		border-bottom-width: 2px;
		border-radius: 0.3125rem;
		background: var(--dn-paper-white);
		color: var(--dn-paper-content);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		line-height: 1;
		white-space: nowrap;
	}

	.dn-shortcut-context .dn-kbd {
		background: var(--dn-paper);
	}
</style>
