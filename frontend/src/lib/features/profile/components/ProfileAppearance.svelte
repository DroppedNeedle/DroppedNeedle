<!--
	Profile > Appearance as folded rows: the theme and the album page flames,
	then the sidebar and the person's own CSS. Choices save at once; the CSS
	keeps its own Save. Theme, flames and CSS are parts of one stored record,
	and each row sends only its own part.
-->
<script lang="ts">
	import {
		getMyAppearanceQuery,
		getMyCssThemesQuery,
		trackPopularityFlames
	} from '$lib/features/profile/queries/appearance.svelte';
	import { flamesSaveFailed } from '$lib/features/profile/state/appearance.svelte';
	import { createProfileSection } from '$lib/features/settings/components/profileSection.svelte';
	import SettingsRow from '$lib/features/settings/components/SettingsRow.svelte';
	import SettingsValue from '$lib/features/settings/components/SettingsValue.svelte';
	import { getSectionPrefsQuery } from '$lib/features/settings/queries/section-prefs.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';
	import CssThemesSection from './CssThemesSection.svelte';
	import CustomCssSection from './CustomCssSection.svelte';
	import SectionPrefsManager from './SectionPrefsManager.svelte';
	import ThemeChooser from './ThemeChooser.svelte';
	import TrackPopularityAppearance from './TrackPopularityAppearance.svelte';

	createProfileSection('appearance');

	const appearance = getMyAppearanceQuery();
	const themes = getMyCssThemesQuery();
	const prefsQuery = getSectionPrefsQuery();

	const THEMES = { dark: 'Dark', light: 'Light', midnight: 'Midnight', system: 'System' };
	const FLAMES = { off: 'Off', standouts: 'Standouts', all: 'All flames' };

	const services = $derived(
		prefsQuery.data?.pages?.sidebar?.filter((item) => item.available) ?? null
	);
	const css = $derived(appearance.data?.custom_css);
	const cssLines = $derived(css?.text.trim() ? css.text.trim().split('\n').length : 0);
	const NOT_SAVED = { label: 'Not saved', tone: 'error' } as const;
</script>

<div class="dn-set-rows">
	<SettingsRow block="theme">
		{#snippet value()}
			<SettingsValue
				text={THEMES[themeStore.preference]}
				quiet={themeStore.preference === 'system' ? 'follows this device' : undefined}
			/>
		{/snippet}
		<ThemeChooser />
	</SettingsRow>
	<SettingsRow block="popular-tracks" chip={flamesSaveFailed() ? NOT_SAVED : null}>
		{#snippet value()}
			<SettingsValue
				loading={!appearance.data && !appearance.isError}
				failed={!appearance.data && appearance.isError}
				text={FLAMES[trackPopularityFlames(appearance.data)]}
				quiet="on album pages"
			/>
		{/snippet}
		<TrackPopularityAppearance />
	</SettingsRow>
</div>

<div class="dn-set-rows">
	<SettingsRow block="sidebar">
		{#snippet value()}
			{#if services && services.length > 0}
				<SettingsValue pills={services.map((item) => ({ label: item.title, on: item.enabled }))} />
			{:else}
				<SettingsValue
					loading={!prefsQuery.data && !prefsQuery.isError}
					failed={!prefsQuery.data && prefsQuery.isError}
					quiet="Nothing to show or hide yet"
				/>
			{/if}
		{/snippet}
		<SectionPrefsManager page="sidebar" />
	</SettingsRow>
	<SettingsRow block="custom-css">
		{#snippet value()}
			{#if !css}
				<SettingsValue loading={!appearance.isError} failed={appearance.isError} />
			{:else if appearance.data && !appearance.data.site.allow_user_css}
				<SettingsValue quiet="Turned off on this server" />
			{:else if cssLines === 0}
				<SettingsValue quiet="None" />
			{:else}
				<SettingsValue
					text={css.enabled ? 'On' : 'Off'}
					quiet="{cssLines} {cssLines === 1 ? 'line' : 'lines'}"
				/>
			{/if}
		{/snippet}
		{#key authStore.user?.id}
			{#if authStore.user}<CustomCssSection />{/if}
		{/key}
	</SettingsRow>
	<SettingsRow block="css-themes">
		{#snippet value()}
			{#if !appearance.data}
				<SettingsValue loading={!appearance.isError} failed={appearance.isError} />
			{:else if !appearance.data.site.allow_user_css}
				<SettingsValue quiet="Turned off on this server" />
			{:else if !themes.data}
				<SettingsValue loading={!themes.isError} failed={themes.isError} />
			{:else if themes.data.length === 0}
				<SettingsValue quiet="None" />
			{:else}
				<SettingsValue
					text={themes.data.length === 1 ? '1 theme' : `${themes.data.length} themes`}
					quiet="saved"
				/>
			{/if}
		{/snippet}
		{#key authStore.user?.id}
			{#if authStore.user}<CssThemesSection />{/if}
		{/key}
	</SettingsRow>
</div>

<p class="text-sm text-muted">Choices save by themselves, for you only.</p>
