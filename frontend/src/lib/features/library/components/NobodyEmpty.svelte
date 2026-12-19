<!--
	An empty "In nobody's library" view, unsearched and unfiltered: it names
	who has the whole library, since anyone on it has every album they kept,
	so the empty list explains itself. Albums, Artists and Tracks share it.
-->
<script lang="ts">
	import { Disc3 } from 'lucide-svelte';
	import { getAdminUsersQuery } from '$lib/features/settings/queries/AdminUsersQueries.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';

	// One page of accounts; past it, or past three names, the rest are "others".
	const NAMED = 3;
	const users = getAdminUsersQuery(() => ({ limit: 100, offset: 0 }));

	const note = $derived.by(() => {
		const page = users.data;
		const whole = (page?.users ?? [])
			.filter((user) => user.library_mode === 'whole')
			.map((user) => user.display_name);
		if (whole.length === 0) return "Every album is in someone's library.";
		const more = whole.length > NAMED || (page?.total ?? 0) > (page?.users.length ?? 0);
		const named = whole.slice(0, NAMED);
		const who = more
			? `${named.join(', ')} and others`
			: named.length === 1
				? named[0]
				: `${named.slice(0, -1).join(', ')} and ${named.at(-1)}`;
		const verb = named.length === 1 && !more ? 'has' : 'have';
		return `${who} ${verb} the whole library, so every album is in someone's.`;
	});
</script>

<EmptyState icon={Disc3} title="Nothing here" description={note} />
