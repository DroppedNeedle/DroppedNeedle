<!--
	One of the person's playlist folders on the Playlists page, the size of
	a playlist row: opening it shows what is filed there, and its menu
	renames or deletes it.
-->
<script lang="ts">
	import { Folder, PencilLine, Trash2 } from 'lucide-svelte';
	import ContextMenu, { type MenuItem } from '$lib/ui/ContextMenu.svelte';

	interface Props {
		name: string;
		/** Folders and playlists directly inside. */
		count: number;
		onopen: () => void;
		onrename: () => void;
		ondelete: () => void;
	}

	let { name, count, onopen, onrename, ondelete }: Props = $props();

	let menu = $derived<MenuItem[]>([
		{ label: 'Rename folder', icon: PencilLine, onclick: onrename },
		{ label: 'Delete folder', icon: Trash2, className: 'text-error', onclick: ondelete }
	]);
</script>

<article class="pl-folder">
	<button type="button" class="pl-folder__open" onclick={onopen}>
		<span class="pl-folder__icon" aria-hidden="true"><Folder class="size-6" /></span>
		<span class="min-w-0">
			<span class="pl-folder__name">{name}</span>
			<span class="pl-folder__meta">{count} item{count === 1 ? '' : 's'}</span>
		</span>
	</button>
	<ContextMenu items={menu} position="end" trigger="button" label={`Actions for folder ${name}`} />
</article>

<style>
	.pl-folder {
		display: flex;
		align-items: center;
		gap: 0.25rem;
		padding: 0.375rem;
		border-radius: var(--radius-box);
		transition: background-color 150ms;
	}
	.pl-folder:hover {
		background-color: color-mix(in oklab, var(--dn-title) 6%, transparent);
	}
	.pl-folder__open {
		display: flex;
		flex: 1;
		min-width: 0;
		align-items: center;
		gap: 0.75rem;
		text-align: left;
	}
	.pl-folder__icon {
		display: grid;
		flex: none;
		place-items: center;
		width: 3.25rem;
		aspect-ratio: 1;
		border: 1px solid var(--dn-line);
		border-radius: 0.375rem;
		color: var(--dn-title);
	}
	.pl-folder__name {
		display: block;
		overflow: hidden;
		font-size: 0.9375rem;
		font-weight: 600;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.pl-folder__meta {
		display: block;
		margin-top: 0.25rem;
		font-family: var(--font-mono);
		font-size: 0.625rem;
		font-weight: 700;
		letter-spacing: 0.12em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
</style>
