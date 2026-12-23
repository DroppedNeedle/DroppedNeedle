<!--
	One of the person's playlist folders on the Playlists page, laid out
	like a playlist row: the whole row links to the folder, and its menu
	renames, moves or deletes it. On the page it is also dragged into
	another folder (`source`) and takes playlists and folders dropped on it
	(`target`).
-->
<script lang="ts">
	import { Folder, FolderInput, PencilLine, Trash2 } from 'lucide-svelte';
	import type { Attachment } from 'svelte/attachments';
	import ContextMenu, { type MenuItem } from '$lib/ui/ContextMenu.svelte';

	interface Props {
		name: string;
		href: string;
		/** Folders directly inside. */
		folders: number;
		/** Playlists directly inside. */
		playlists: number;
		onrename: () => void;
		onmove: () => void;
		ondelete: () => void;
		source?: Attachment<HTMLElement>;
		target?: Attachment<HTMLElement>;
	}

	let { name, href, folders, playlists, onrename, onmove, ondelete, source, target }: Props =
		$props();

	let meta = $derived(
		[
			playlists > 0 ? `${playlists} playlist${playlists === 1 ? '' : 's'}` : null,
			folders > 0 ? `${folders} folder${folders === 1 ? '' : 's'}` : null
		]
			.filter(Boolean)
			.join(' · ') || 'Empty'
	);

	let menu = $derived<MenuItem[]>([
		{ label: 'Rename folder', icon: PencilLine, onclick: onrename },
		{ label: 'Move folder', icon: FolderInput, onclick: onmove },
		{ label: 'Delete folder', icon: Trash2, className: 'text-error', onclick: ondelete }
	]);
</script>

<article class="pl-folder" {@attach source} {@attach target}>
	<span class="pl-folder__icon" aria-hidden="true"><Folder class="size-6" /></span>
	<a {href} class="pl-folder__link" draggable={source ? false : undefined}>
		<h3 class="pl-folder__name">{name}</h3>
		<p class="pl-folder__meta">{meta}</p>
	</a>
	<div class="pl-folder__actions">
		<ContextMenu
			items={menu}
			position="end"
			trigger="button"
			label={`Actions for folder ${name}`}
		/>
	</div>
</article>

<style>
	.pl-folder {
		position: relative;
		display: grid;
		grid-template-columns: 3.25rem minmax(0, 1fr) auto;
		align-items: center;
		gap: 0.75rem;
		min-width: 0;
		padding: 0.375rem;
		border: 1px solid transparent;
		border-radius: var(--radius-box);
		transition:
			background-color 150ms,
			border-color 150ms;
	}
	.pl-folder:hover,
	.pl-folder:focus-within {
		border-color: var(--dn-line);
		background-color: var(--color-base-200);
	}
	.pl-folder:global([data-drop-over]) {
		border-color: var(--dn-focus);
		background-color: var(--color-base-200);
	}

	.pl-folder__icon {
		display: grid;
		place-items: center;
		width: 3.25rem;
		aspect-ratio: 1;
		border: 1px solid var(--dn-line);
		border-radius: 0.375rem;
		background-color: var(--color-base-300);
		color: var(--dn-title);
	}

	/* the link fills the row, so a click anywhere but the menu opens it */
	.pl-folder__link {
		display: flex;
		min-width: 0;
		flex-direction: column;
		gap: 0.25rem;
	}
	.pl-folder__link::after {
		content: '';
		position: absolute;
		inset: 0;
		border-radius: var(--radius-box);
	}
	.pl-folder__link:focus-visible {
		outline: none;
	}
	.pl-folder__link:focus-visible::after {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
	}

	.pl-folder__name {
		overflow: hidden;
		font-size: 0.9375rem;
		font-weight: 600;
		line-height: 1.25;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--color-base-content);
	}

	.pl-folder__meta {
		overflow: hidden;
		font-family: var(--font-mono);
		font-size: 0.625rem;
		font-weight: 700;
		letter-spacing: 0.12em;
		text-overflow: ellipsis;
		text-transform: uppercase;
		white-space: nowrap;
		color: var(--dn-muted);
	}

	.pl-folder__actions {
		position: relative;
		z-index: 1;
	}
	/* a mouse sees the menu on hover and focus; a touch screen always does */
	@media (hover: hover) {
		.pl-folder__actions {
			opacity: 0;
			transition: opacity 150ms;
		}
		.pl-folder:hover .pl-folder__actions,
		.pl-folder:focus-within .pl-folder__actions {
			opacity: 1;
		}
	}

	@media (prefers-contrast: more) {
		.pl-folder__meta {
			color: var(--color-base-content);
		}
	}
</style>
