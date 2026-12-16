// The setup checklist on Settings > Download Client: what is set up and what
// is left, worked out once for the row's value and its body.
import {
	getDownloadClientConfigQuery,
	getDownloadClientStatusQuery
} from '$lib/features/downloads/queries/DownloadClientQueries.svelte';
import {
	getDeemixConfigQuery,
	getNzbgetConfigQuery,
	getSabnzbdConfigQuery
} from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
import { getLibraryRunHistoryQuery } from '$lib/features/library-management/queries/LibraryOperationQueries.svelte';
import { getTargetLibrarySettingsQuery } from '$lib/features/library-management/queries/LibraryPolicyQueries.svelte';
import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';

/** Call while a component initialises. */
export function createSetupChecklist() {
	const libQuery = getTargetLibrarySettingsQuery();
	const runHistoryQuery = getLibraryRunHistoryQuery();
	const dcQuery = getDownloadClientConfigQuery();
	const statusQuery = getDownloadClientStatusQuery();
	const sabQuery = getSabnzbdConfigQuery();
	const nzbgetQuery = getNzbgetConfigQuery();
	const deemixQuery = getDeemixConfigQuery();
	const integration = useIntegrationStatus();

	const hasLibraryPath = $derived((libQuery.data?.library_roots.length ?? 0) > 0);
	const slskdConfigured = $derived(Boolean(dcQuery.data?.url && dcQuery.data?.api_key));
	const sabnzbdEnabled = $derived(sabQuery.data?.enabled === true && Boolean(sabQuery.data?.url));
	const nzbgetEnabled = $derived(
		nzbgetQuery.data?.enabled === true && Boolean(nzbgetQuery.data?.url)
	);
	const deemixEnabled = $derived(
		deemixQuery.data?.enabled === true && Boolean(deemixQuery.data?.url)
	);
	const mountOk = $derived(statusQuery.data?.mount?.ok === true);
	const hasAcoustid = $derived(Boolean(libQuery.data?.acoustid_api_key));
	// Done once ANY scan run has terminalized (completed, cancelled,
	// superseded, or failed all count - the scan ran). Derived from run
	// history.
	const hasTerminalScanRun = $derived(
		(runHistoryQuery.data?.pages ?? []).some((page) =>
			(page.items ?? []).some(
				(run) =>
					run.terminal_at != null ||
					run.state === 'completed' ||
					run.state === 'cancelled' ||
					run.state === 'superseded_policy_changed' ||
					run.state === 'failed'
			)
		)
	);

	// The server's one readiness answer: any source that can fetch, a plugin's
	// included. The slskd mount item only appears once Soulseek is set up.
	const aSourceConfigured = $derived(integration.current.download_client);
	const aClientConfigured = $derived(
		slskdConfigured || sabnzbdEnabled || nzbgetEnabled || deemixEnabled
	);

	const items = $derived([
		{ label: 'Add a library path', done: hasLibraryPath, required: true, optional: false },
		{
			label: 'Add an indexer, or configure Soulseek or Deemix',
			done: aSourceConfigured,
			required: true,
			optional: false
		},
		{
			label: 'Configure a download client (slskd, a Usenet client or Deemix)',
			done: aClientConfigured,
			required: true,
			optional: false
		},
		...(slskdConfigured
			? [
					{
						label: "Mount slskd's downloads folder",
						done: mountOk,
						required: true,
						optional: false
					}
				]
			: []),
		{ label: 'Run a library scan', done: hasTerminalScanRun, required: false, optional: true },
		{ label: 'Set an AcoustID key', done: hasAcoustid, required: false, optional: true }
	]);

	const doneCount = $derived(items.filter((i) => i.done).length);
	const requiredDone = $derived(items.filter((i) => i.required).every((i) => i.done));

	// Every read it counts has answered, so nothing shows as to do by mistake.
	const ready = $derived(
		[libQuery, dcQuery, sabQuery, nzbgetQuery, deemixQuery].every((q) => q.data !== undefined) &&
			integration.current.loaded
	);

	return {
		get ready() {
			return ready;
		},
		get items() {
			return items;
		},
		get doneCount() {
			return doneCount;
		},
		get requiredDone() {
			return requiredDone;
		},
		/** The first required item not done yet, or undefined. */
		get next() {
			return items.find((item) => item.required && !item.done);
		}
	};
}

export type SetupChecklist = ReturnType<typeof createSetupChecklist>;
