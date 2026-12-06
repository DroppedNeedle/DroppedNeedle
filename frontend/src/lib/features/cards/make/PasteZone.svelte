<!--
	Where a card file lands: a dashed drop zone for a `.dncard.html` (or a
	`.dncard.json` where `accept` takes it), which also opens the file
	picker. The text of the file goes to `ontext`; a file too big or not
	text goes to `onrefuse` with why.
-->
<script lang="ts">
	import { Download } from 'lucide-svelte';

	interface Props {
		ontext: (text: string, filename: string) => void;
		onrefuse: (message: string) => void;
		/** What the picker offers. */
		accept?: string;
		/** The zone's words. */
		label?: string;
	}

	let {
		ontext,
		onrefuse,
		accept = '.html,.htm,text/html',
		label = 'Drop a .dncard.html file here, or choose one'
	}: Props = $props();

	const MAX_FILE_BYTES = 512 * 1024;
	const id = $props.id();
	let over = $state(false);

	async function take(file: File | undefined) {
		if (!file) return;
		if (file.size > MAX_FILE_BYTES) {
			onrefuse('That file is too big for a card.');
			return;
		}
		try {
			ontext(await file.text(), file.name);
		} catch {
			onrefuse("Couldn't read that file.");
		}
	}

	function drop(event: DragEvent) {
		event.preventDefault();
		over = false;
		void take(event.dataTransfer?.files?.[0]);
	}
</script>

<label
	class="dn-paste-zone"
	class:is-over={over}
	for={id}
	ondragenter={(event) => {
		event.preventDefault();
		over = true;
	}}
	ondragover={(event) => event.preventDefault()}
	ondragleave={() => (over = false)}
	ondrop={drop}
>
	<Download class="size-4 shrink-0" aria-hidden="true" />
	<span>{label}</span>
	<input
		{id}
		class="sr-only"
		type="file"
		{accept}
		onchange={(event) => {
			const input = event.currentTarget;
			void take(input.files?.[0]);
			input.value = '';
		}}
	/>
</label>

<style>
	.dn-paste-zone {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		min-height: 2.75rem;
		padding: 0.625rem 0.75rem;
		border: 1px dashed var(--dn-action-edge);
		border-radius: var(--radius-box, 0.75rem);
		font-size: 0.8125rem;
		color: var(--dn-muted);
		cursor: pointer;
		transition: background-color 150ms;
	}
	.dn-paste-zone:hover,
	.dn-paste-zone.is-over {
		background: var(--dn-selected);
		color: var(--color-base-content);
	}
	.dn-paste-zone:has(:focus-visible) {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
	}
</style>
