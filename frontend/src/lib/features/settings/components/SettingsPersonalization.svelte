<!--
	Personalization, for admins: who arranges Home (everyone their own, the
	house layout as everyone's start, or the house layout for all), the house
	layout in a line of real facts with the way to edit it, and, while House
	default is the saved mode, resetting everyone who arranged their own Home
	back to the house layout. Below it, custom cards: who may make Code
	cards and the plugin routes they may call, saved on their own, then
	the named feeds cards read, each saved on its own.
-->
<script lang="ts">
	import { settingsBlock } from './settingsLanding';
	import { LayoutDashboard, RotateCcw } from 'lucide-svelte';
	import CustomCardsSection from './CustomCardsSection.svelte';
	import NamedFeedsCard from './NamedFeedsCard.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import {
		createResetEveryoneMutation,
		createSavePersonalizationMutation,
		getAdminLayoutQuery,
		getPersonalizationQuery,
		type PersonalizationMode
	} from '$lib/features/home/queries/layouts.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import RadioCards from '$lib/ui/RadioCards.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { formatLastUpdated } from '$lib/utils/formatting';

	const section = createSettingsSection(
		getPersonalizationQuery(() => true),
		createSavePersonalizationMutation()
	);
	const house = getAdminLayoutQuery('home', () => true);
	const resetEveryone = createResetEveryoneMutation('home');
	let confirming = $state(false);

	const MODES: { value: PersonalizationMode; label: string; description: string }[] = [
		{
			value: 'allow',
			label: 'Allow',
			description: 'Everyone arranges their own Home. New accounts start from the default.'
		},
		{
			value: 'house_default',
			label: 'House default',
			description:
				"People who haven't arranged Home start from the house layout. They can still change theirs."
		},
		{
			value: 'force',
			label: 'Force',
			description:
				"Everyone sees the house layout and can't change it. Their own layouts are kept for later."
		}
	];

	const savedMode = $derived(section.saved?.mode ?? 'allow');
	const overrides = $derived(house.data?.personal_override_count ?? 0);
	const facts = $derived.by(() => {
		const data = house.data;
		if (!data) return '';
		if (!data.is_customized) return 'Not set up yet. It starts as a copy of the default.';
		const widgets = data.document.items.length;
		const custom = data.document.items.filter((item) => item.kind !== 'builtin').length;
		return [
			`${widgets} widget${widgets === 1 ? '' : 's'}`,
			`${custom} custom`,
			data.updated_at ? `saved ${formatLastUpdated(new Date(data.updated_at))}` : null
		]
			.filter(Boolean)
			.join(' · ');
	});
	const ownLayouts = $derived(
		`${overrides} ${overrides === 1 ? 'person has' : 'people have'} their own layout`
	);

	async function resetAll() {
		const answer = await resetEveryone.mutateAsync();
		toastStore.show({
			message: `${answer.cleared_users} ${answer.cleared_users === 1 ? 'Home' : 'Homes'} reset to the house layout`,
			type: 'success'
		});
	}
</script>

<div class="space-y-5">
	<SettingsPaneHeader title="Personalization" description="How Home is laid out for everyone." />

	<Card variant="bordered" {@attach settingsBlock('home-layout')}>
		<h2 class="dn-set-title">Home layout</h2>
		<QueryBoundary query={section} what="the personalization settings">
			{#snippet children(draft)}
				<div class="mt-4 space-y-5">
					<RadioCards
						label="Home layout"
						options={MODES}
						bind:value={() => draft.mode ?? 'allow', (mode) => (draft.mode = mode)}
					/>

					<Card variant="bordered" padding="md">
						<p class="dn-set-kicker">
							<LayoutDashboard class="size-4" aria-hidden="true" />
							House layout
						</p>
						<p class="mt-2 text-sm" role="status">
							{#if house.isError}
								Couldn't read the house layout.
							{:else}
								{facts}{#if house.data}<span aria-hidden="true">
										&nbsp;·&nbsp;
									</span>{ownLayouts}{/if}
							{/if}
						</p>
						<div class="mt-4 flex flex-wrap gap-2">
							<Button variant="outline" size="sm" href={withBasePath('/?customise=house')}>
								Edit house layout
							</Button>
							{#if savedMode === 'house_default'}
								<Button
									variant="danger-outline"
									size="sm"
									icon={RotateCcw}
									disabled={overrides === 0}
									onclick={() => (confirming = true)}
								>
									Reset everyone to the house layout
								</Button>
							{/if}
						</div>
					</Card>

					<SaveBar {...section.bar} />
				</div>
			{/snippet}
		</QueryBoundary>
	</Card>

	<CustomCardsSection />
	<NamedFeedsCard />
</div>

<ConfirmDialog
	bind:open={confirming}
	title="Reset everyone's Home?"
	message="{overrides} {overrides === 1
		? 'person who arranged their own Home gets'
		: 'people who arranged their own Home get'} the house layout instead. Their custom widgets are removed."
	confirmLabel="Reset everyone"
	cancelLabel="Keep their layouts"
	tone="danger"
	pending={resetEveryone.isPending}
	onconfirm={resetAll}
/>
