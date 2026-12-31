<script module lang="ts">
	import { SvelteMap } from 'svelte/reactivity';

	const NOTIFICATION_COOLDOWN_MS = 10 * 60 * 1000;
	const notifiedAt = new SvelteMap<string, number>();

	function createLazyLoader<T>(load: () => Promise<T>): () => Promise<T> {
		let cached: T | null = null;
		let loading: Promise<T> | null = null;
		return () => {
			if (cached !== null) return Promise.resolve(cached);
			if (!loading) {
				loading = load()
					.then((value) => {
						cached = value;
						return value;
					})
					.catch((err) => {
						loading = null;
						throw err;
					});
			}
			return loading;
		};
	}

	type PopoverComponent = (typeof import('$lib/ui/Popover.svelte'))['default'];
	// Healthy Home loads never render a health badge; keep Popover off the
	// initial Home bundle and load it only when a non-admin's degraded service appears.
	const loadPopover = createLazyLoader<PopoverComponent>(() =>
		import('$lib/ui/Popover.svelte').then((mod) => mod.default)
	);

	type AdminProblemsPopoverComponent =
		(typeof import('$lib/features/health/components/AdminProblemsPopover.svelte'))['default'];
	// Admin health marks pull Popover, problemText, StatusChip and the popover
	// itself only when there is a problem to show.
	const loadAdminProblemsPopover = createLazyLoader<AdminProblemsPopoverComponent>(() =>
		import('$lib/features/health/components/AdminProblemsPopover.svelte').then((mod) => mod.default)
	);
</script>

<script lang="ts">
	import { Activity, TriangleAlert } from 'lucide-svelte';
	import { getSystemHealthQuery } from '$lib/features/settings/queries/system.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { PROVIDER_NAMES } from '$lib/utils/serviceError';
	import type { ServiceHealthItem } from '$lib/features/settings/queries/system.svelte';
	import { getAdminProblemsQuery } from '$lib/features/health/queries/problems.svelte';
	import { pruneSeenProblems } from '$lib/features/health/state/problemAttention.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';

	interface Props {
		/** On a phone, the admin's mark is its icon alone: the bar has no room for its words. */
		compact?: boolean;
		/** Bindable indicator state so TopBar can collapse its wordmark on narrow phones. */
		active?: boolean;
	}

	let { compact = false, active = $bindable(false) }: Props = $props();

	const query = getSystemHealthQuery();
	// Admins see one mark for everything the Health tab lists; everyone
	// else sees the outside services' dot.
	const problemsQuery = getAdminProblemsQuery();
	const problems = $derived(problemsQuery.data?.problems ?? []);
	const degraded = $derived<ServiceHealthItem[]>(query.data?.degraded ?? []);
	const hasDegradation = $derived(degraded.length > 0);

	// Health entries that are not an outside service, or that people know by
	// what they show rather than where it comes from.
	const healthNames: Record<string, string> = {
		wikidata: 'Wikipedia',
		acquisition_cleanup: 'Download cleanup'
	};

	function serviceLabel(s: string): string {
		return healthNames[s] ?? PROVIDER_NAMES[s] ?? s.charAt(0).toUpperCase() + s.slice(1);
	}

	function fallbackLabel(f: string | null | undefined): string | null {
		if (!f) return null;
		return serviceLabel(f);
	}

	// Track each service:capability independently so a healing outage stays quiet
	// when it returns, while a newly degraded capability can still speak up.
	$effect(() => {
		const now = Date.now();
		for (const [key, lastNotified] of notifiedAt) {
			if (now - lastNotified >= NOTIFICATION_COOLDOWN_MS) {
				notifiedAt.delete(key);
			}
		}

		const eligible = degraded.filter((item) => {
			const key = `${item.service}:${item.capability}`;
			return !notifiedAt.has(key);
		});

		if (!eligible.length) return;

		for (const item of eligible) {
			notifiedAt.set(`${item.service}:${item.capability}`, now);
		}

		const names = [...new Set(eligible.map((d) => serviceLabel(d.service)))];
		const cleanup = eligible.find((d) => d.service === 'acquisition_cleanup');
		if (cleanup && eligible.length === 1) {
			// the backend message already carries the retry note - show it verbatim
			toastStore.show({
				message: cleanup.message,
				type: 'info'
			});
			return;
		}
		if (cleanup) {
			const serviceVerb = names.length === 1 ? 'is' : 'are';
			toastStore.show({
				message: `${names.join(', ')} ${serviceVerb} having problems. Retrying automatically.`,
				type: 'info'
			});
			return;
		}
		// only claim "using a fallback" when every eligible service has one; most
		// (MusicBrainz, Last.fm, Wikipedia) don't, and the blanket line would lie
		const tail = eligible.every((d) => d.fallback) ? 'using a fallback for now.' : 'auto-retrying.';
		toastStore.show({
			message: `Trouble reaching ${names.join(', ')} - ${tail}`,
			type: 'info'
		});
	});

	let Popover = $state<PopoverComponent | null>(null);
	let AdminProblemsPopover = $state<AdminProblemsPopoverComponent | null>(null);
	const needsIndicator = $derived(authStore.isAdmin ? problems.length > 0 : hasDegradation);

	$effect(() => {
		active = needsIndicator;
	});

	$effect(() => {
		if (authStore.isAdmin || !hasDegradation || Popover) return;
		void loadPopover().then(
			(component) => {
				Popover = component;
			},
			(err) => {
				console.error('Loading health popover failed', err);
			}
		);
	});

	$effect(() => {
		if (!authStore.isAdmin || problems.length === 0 || AdminProblemsPopover) return;
		void loadAdminProblemsPopover().then(
			(component) => {
				AdminProblemsPopover = component;
			},
			(err) => {
				console.error('Loading admin health popover failed', err);
			}
		);
	});

	$effect(() => {
		if (!authStore.isAdmin || !problemsQuery.data) return;
		pruneSeenProblems(problems);
	});
</script>

{#if authStore.isAdmin}
	{#if problems.length > 0 && AdminProblemsPopover}
		<AdminProblemsPopover {problems} {compact} />
	{/if}
{:else if hasDegradation && Popover}
	<div class="relative">
		<Popover
			look="icon"
			icon={Activity}
			label="Service status: {degraded.length} degraded"
			title="Service status"
			buttonClass="text-warning"
			padding="none"
		>
			<div class="flex items-center gap-2 border-b border-line px-4 py-2.5">
				<TriangleAlert class="h-4 w-4 text-warning" aria-hidden="true" />
				<span class="text-sm font-semibold">
					{degraded.length}
					{degraded.length === 1 ? 'service' : 'services'} degraded
				</span>
			</div>
			<ul class="divide-y divide-line">
				{#each degraded as item (item.service + ':' + item.capability)}
					{@const fb = fallbackLabel(item.fallback)}
					<li class="px-4 py-3">
						<div class="flex items-center gap-2">
							<span class="h-2 w-2 shrink-0 rounded-full bg-warning" aria-hidden="true"></span>
							<span class="text-sm font-medium">{serviceLabel(item.service)}</span>
							<span class="text-xs text-muted">· {item.capability}</span>
						</div>
						<p class="mt-1 pl-4 text-xs text-muted">{item.message}</p>
						{#if fb}
							<p class="mt-0.5 pl-4 text-xs text-muted">
								Using <span class="font-medium text-muted">{fb}</span> instead. Auto-retrying.
							</p>
						{/if}
					</li>
				{/each}
			</ul>
		</Popover>
		<span
			class="pointer-events-none absolute right-1.5 top-1.5 h-2.5 w-2.5 rounded-full bg-warning ring-2 ring-base-100"
			aria-hidden="true"
		></span>
	</div>
{/if}
