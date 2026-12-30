<!--
	What a library list shows, under its title: the caller's library or
	everything on the server, and for an admin the albums in nobody's
	library. Albums, Artists and Tracks share it, and keep it in the address
	as `show` (absent for the caller's library). `readView` reads it back:
	no view is the caller's own library, which is the server's default.
-->
<script lang="ts" module>
	import { authStore } from '$lib/stores/authStore.svelte';

	export type LibraryView = 'server' | 'nobody';

	export function readView(params: URLSearchParams): LibraryView | undefined {
		const show = params.get('show');
		if (show === 'server') return show;
		if (show === 'nobody' && authStore.isAdmin) return show;
		return undefined;
	}
</script>

<script lang="ts">
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';

	interface Props {
		value: LibraryView | undefined;
		/** Show the admin-only "In nobody's library" option (default true). */
		showNobody?: boolean;
		/** Visual size of the segmented control (default `'sm'`). */
		size?: 'xs' | 'sm';
		/** The `show` value to put in the address; null for the caller's library. */
		onchange: (show: LibraryView | null) => void;
	}

	let { value, showNobody = true, size = 'sm', onchange }: Props = $props();

	const options = $derived([
		{ value: 'mine' as const, label: 'My library' },
		{ value: 'server' as const, label: 'On the server' },
		...(showNobody && authStore.isAdmin
			? [{ value: 'nobody' as const, label: "In nobody's library" }]
			: [])
	]);
</script>

<SegmentedChoice
	label="Show"
	{size}
	{options}
	value={value ?? 'mine'}
	onchange={(next) => onchange(next === 'mine' ? null : next)}
/>
