<!-- The theme cards, in Profile's Theme row. A choice shows at once and is saved to the account. -->
<script lang="ts">
	import { themeStore, type ThemePreference } from '$lib/stores/theme.svelte';
	import { createThemeSaver } from '$lib/features/profile/state/appearance.svelte';
	import RadioCards from '$lib/ui/RadioCards.svelte';

	const options: { value: ThemePreference; label: string; description: string }[] = [
		{ value: 'dark', label: 'Dark', description: 'The default look.' },
		{ value: 'light', label: 'Light', description: 'Light surfaces with darker accents.' },
		{ value: 'midnight', label: 'Midnight', description: 'Dark, with dark paper cards.' },
		{
			value: 'system',
			label: 'System',
			description: "Follow this device's light or dark setting."
		}
	];

	// A failed save keeps the choice on screen; the next load corrects it.
	const saveTheme = createThemeSaver();
</script>

<RadioCards
	label="Theme"
	{options}
	value={themeStore.preference}
	onchange={saveTheme}
	class="grid-cols-2 lg:grid-cols-4"
/>
