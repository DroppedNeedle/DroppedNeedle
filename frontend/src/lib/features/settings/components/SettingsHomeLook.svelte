<!--
	Settings > Home and look as folded rows with one save for the page: who
	arranges Home, code cards and the feeds they read, the site's CSS and the
	store buy links point to. Each is its own stored record.
-->
<script lang="ts">
	import { getCustomCardsSettingsQuery } from '$lib/features/cards/queries/cards.svelte';
	import { getPersonalizationQuery } from '$lib/features/home/queries/layouts.svelte';
	import { getSiteAppearanceQuery } from '$lib/features/settings/queries/appearance.svelte';
	import { getAdminCardFeedsQuery } from '$lib/features/settings/queries/cardFeeds.svelte';
	import {
		createSaveGetItSettingsMutation,
		getGetItSettingsQuery
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import CustomCardsSection from './CustomCardsSection.svelte';
	import { CODE_CARD_POLICIES } from './customCards';
	import SettingsAppearance from './SettingsAppearance.svelte';
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsPersonalization from './SettingsPersonalization.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import { createSettingsPage } from './settingsPage.svelte';

	const page = createSettingsPage('home-look');
	const getIt = createSettingsSection(getGetItSettingsQuery(), createSaveGetItSettingsMutation());
	const layoutQuery = getPersonalizationQuery(() => true);
	const cardsQuery = getCustomCardsSettingsQuery(() => true);
	const feedsQuery = getAdminCardFeedsQuery(() => true);
	const cssQuery = getSiteAppearanceQuery();

	// The storefronts the iTunes fallback can target.
	const REGIONS = [
		{ value: 'US', label: 'United States' },
		{ value: 'GB', label: 'United Kingdom' },
		{ value: 'DE', label: 'Germany' },
		{ value: 'FR', label: 'France' },
		{ value: 'NL', label: 'Netherlands' },
		{ value: 'SE', label: 'Sweden' },
		{ value: 'AU', label: 'Australia' },
		{ value: 'CA', label: 'Canada' },
		{ value: 'JP', label: 'Japan' },
		{ value: 'BR', label: 'Brazil' }
	];
	const LAYOUT_MODES = {
		allow: 'Everyone arranges their own',
		house_default: 'House layout to start from',
		force: 'House layout for everyone'
	};

	const feeds = $derived(feedsQuery.data?.feeds.length);
	const css = $derived(cssQuery.data);
	const NOT_LOADED = { label: 'Not loaded', tone: 'error' } as const;
	const failed = (query: { data?: unknown; isError: boolean }) => !query.data && query.isError;
</script>

<div class="flex flex-col gap-4">
	<SettingsPaneHeader page="home-look" />

	<div class="dn-set-rows">
		<SettingsRow block="home-layout" chip={failed(layoutQuery) ? NOT_LOADED : null}>
			{#snippet value()}
				<SettingsValue
					loading={!layoutQuery.data && !layoutQuery.isError}
					failed={failed(layoutQuery)}
					text={LAYOUT_MODES[layoutQuery.data?.mode ?? 'allow']}
				/>
			{/snippet}
			<SettingsPersonalization />
		</SettingsRow>
		<SettingsRow block="code-cards" chip={failed(cardsQuery) ? NOT_LOADED : null}>
			{#snippet value()}
				<SettingsValue
					loading={!cardsQuery.data && !cardsQuery.isError}
					failed={failed(cardsQuery)}
					text={CODE_CARD_POLICIES.find(
						(policy) => policy.value === (cardsQuery.data?.code_cards_policy ?? 'admins_only')
					)?.label}
					quiet={feeds !== undefined ? `${feeds} ${feeds === 1 ? 'feed' : 'feeds'}` : undefined}
				/>
			{/snippet}
			<CustomCardsSection />
		</SettingsRow>
	</div>

	<div class="dn-set-rows">
		<SettingsRow block="site-css" chip={failed(cssQuery) ? NOT_LOADED : null}>
			{#snippet value()}
				<SettingsValue
					loading={!css && !cssQuery.isError}
					failed={failed(cssQuery)}
					text={css?.site_css.trim()
						? `${css.site_css.length.toLocaleString()} characters`
						: 'Empty'}
					quiet={css
						? css.allow_user_css
							? 'people can add their own'
							: "people's own CSS is off"
						: undefined}
				/>
			{/snippet}
			<SettingsAppearance />
		</SettingsRow>
		<SettingsRow block="buy-links" chip={getIt.isError && !getIt.saved ? NOT_LOADED : null}>
			{#snippet value()}
				<SettingsValue
					loading={!getIt.saved && !getIt.isError}
					failed={!getIt.saved && getIt.isError}
					text={REGIONS.find((region) => region.value === getIt.saved?.store_region)?.label ??
						getIt.saved?.store_region}
					quiet="store for iTunes links"
				/>
			{/snippet}
			<QueryBoundary query={getIt} what="the buy link settings">
				{#snippet children(draft)}
					<p class="text-sm text-muted">
						Album pages list Bandcamp first, then other stores, with an iTunes link when MusicBrainz
						has none.
					</p>
					<div class="max-w-xs">
						<SelectField
							label="Store region"
							bind:value={draft.store_region}
							options={REGIONS}
							help="The storefront iTunes links point to."
							error={getIt.fieldError('store_region', 'Store region')}
						/>
					</div>
					<SaveBar {...getIt.bar} />
				{/snippet}
			</QueryBoundary>
		</SettingsRow>
	</div>

	<SettingsPageBar {page} />
</div>
