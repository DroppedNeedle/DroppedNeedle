<!-- Genres in a line of text, each a link to its genre page. -->
<script lang="ts">
	import { withBasePath } from '$lib/utils/basePath';

	let { genres }: { genres: string[] } = $props();
</script>

<span>
	{#each genres as genre, index (genre)}{index > 0 ? ', ' : ''}<a
			href={withBasePath(`/genre?name=${encodeURIComponent(genre)}`)}
			class="hover:underline"
		>
			{genre}
		</a>{/each}
</span>
