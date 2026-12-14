<!-- The one mark for local files, wherever they are a place or a source. -->
<script lang="ts">
	import FolderOpen from 'lucide-svelte/icons/folder-open';

	let { class: className = 'h-6 w-6' }: { class?: string } = $props();
</script>

<FolderOpen class={className} aria-hidden="true" />
