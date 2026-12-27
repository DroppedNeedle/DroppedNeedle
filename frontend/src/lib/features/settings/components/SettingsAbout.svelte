<!--
	Settings > About as two rows that open by themselves: the version, with
	Check for updates, what is new and the release history (each old release
	folded), and how to support development.
-->
<script lang="ts">
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import { createSettingsPage } from './settingsPage.svelte';
	import '$lib/shell/release-notes.css';
	import {
		getVersionQuery,
		getUpdateCheckQuery,
		getReleaseHistoryQuery
	} from '$lib/shell/version.svelte';
	import SafeHtml from '$lib/ui/SafeHtml.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import { Calendar, ExternalLink, RefreshCw, Tag } from 'lucide-svelte';
	import GitHubIcon from '$lib/media/icons/GitHubIcon.svelte';
	import KofiIcon from '$lib/media/icons/KofiIcon.svelte';
	import Button from '$lib/ui/Button.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';

	const page = createSettingsPage('about');

	const versionQuery = getVersionQuery();
	const updateCheckQuery = getUpdateCheckQuery();
	const releaseHistoryQuery = getReleaseHistoryQuery();

	const version = $derived(versionQuery.data);
	const updateCheck = $derived(updateCheckQuery.data);
	const releases = $derived(releaseHistoryQuery.data);
	const isCheckingUpdate = $derived(updateCheckQuery.isFetching);

	/** A release's opening paragraph (with its heading, if it starts with one), and the rest. */
	function splitNotes(body: string): { lead: string; rest: string } {
		const paragraphs = body.trim().split(/\n\s*\n/);
		const take = paragraphs[0]?.startsWith('#') && paragraphs.length > 1 ? 2 : 1;
		return {
			lead: paragraphs.slice(0, take).join('\n\n'),
			rest: paragraphs.slice(take).join('\n\n')
		};
	}

	function formatDate(dateStr: string): string | null {
		const date = new Date(dateStr);
		if (Number.isNaN(date.getTime())) return null;
		return date.toLocaleDateString('en-US', {
			year: 'numeric',
			month: 'long',
			day: 'numeric'
		});
	}
</script>

<div class="flex flex-col gap-4">
	<SettingsPaneHeader page="about" />

	<div class="dn-set-rows">
		<SettingsRow
			block="version"
			chip={updateCheck?.update_available ? { label: 'Update', tone: 'info' } : null}
		>
			{#snippet value()}
				<SettingsValue
					loading={!version && !versionQuery.isError}
					failed={!version && versionQuery.isError}
					text={version?.version}
					quiet={updateCheck?.update_available && updateCheck.latest_version
						? `${updateCheck.latest_version} is out`
						: version?.channel === 'beta'
							? 'beta channel'
							: undefined}
				/>
			{/snippet}
			<QueryBoundary query={versionQuery} what="the version">
				{#snippet children(version)}
					<div class="flex flex-wrap items-center gap-3">
						<StatusChip tone="action" class="font-mono">{version.version}</StatusChip>
						{#if version.channel === 'beta'}
							<StatusChip tone="neutral" size="xs">Beta channel</StatusChip>
						{/if}
						{#if version.build_date && formatDate(version.build_date)}
							<span class="flex items-center gap-1 text-xs text-muted">
								<Calendar class="size-3" aria-hidden="true" />
								Built {formatDate(version.build_date)}
							</span>
						{/if}
						<div class="flex flex-1 flex-wrap justify-end gap-2">
							<Button
								variant="outline"
								size="sm"
								icon={RefreshCw}
								loading={isCheckingUpdate}
								onclick={() => updateCheckQuery.refetch()}
							>
								Check for updates
							</Button>
							<Button
								variant="ghost"
								size="sm"
								href={outsideLink('https://github.com/DroppedNeedle/DroppedNeedle')}
								target="_blank"
								rel="noopener noreferrer"
							>
								<GitHubIcon class="size-4" />
								View on GitHub
								<ExternalLink class="size-3" aria-hidden="true" />
							</Button>
						</div>
					</div>
					<p class="text-sm" role="status">
						{#if updateCheck}
							{#if updateCheck.update_available && updateCheck.latest_version}
								<span class="font-semibold">
									{updateCheck.latest_release?.prerelease ? 'Beta update' : 'Update'} available: {updateCheck.latest_version}.
								</span>
								<span class="text-muted">
									{#if updateCheck.comparison_failed}
										Simulated: a dev build can't compare versions.
									{:else}
										You're on {updateCheck.current_version}.
									{/if}
								</span>
								{#if outsideLink(updateCheck.latest_release?.html_url)}
									<a
										class="link link-primary"
										href={outsideLink(updateCheck.latest_release?.html_url)}
										target="_blank"
										rel="noopener noreferrer"
									>
										View release
									</a>
								{/if}
							{:else if updateCheck.check_failed}
								<span class="text-warning">Couldn't check for updates.</span>
							{:else if updateCheck.comparison_failed}
								<span class="text-warning">Couldn't compare versions: unrecognized format.</span>
							{:else}
								<span class="text-success">
									You're on the latest version{version.channel === 'beta' ? ' (beta channel)' : ''}.
								</span>
							{/if}
						{:else if updateCheckQuery.isError}
							<span class="text-warning">Couldn't check for updates.</span>
						{/if}
					</p>
				{/snippet}
			</QueryBoundary>

			{#if updateCheck?.update_available && updateCheck.latest_release?.body}
				{@const notes = splitNotes(updateCheck.latest_release.body)}
				<section class="rounded-box border border-line bg-base-100 p-4">
					<h4 class="dn-set-kicker">
						<Tag class="size-4" aria-hidden="true" />
						What's new in {updateCheck.latest_version}
					</h4>
					{#if updateCheck.latest_release.published_at}
						<p class="text-xs text-muted">
							Released {formatDate(updateCheck.latest_release.published_at)}
						</p>
					{/if}
					<SafeHtml
						markdown={notes.lead}
						class="release-notes-prose prose prose-sm mt-2 max-w-none"
					/>
					{#if notes.rest}
						<details class="mt-3 border-t border-line pt-2">
							<summary class="cursor-pointer py-1 text-sm text-muted">Read the full notes</summary>
							<SafeHtml
								markdown={notes.rest}
								class="release-notes-prose prose prose-sm mt-2 max-w-none"
							/>
						</details>
					{/if}
				</section>
			{/if}

			<details class="dn-set-details">
				<summary>
					Release history{releases ? ` (${releases.length})` : ''}
				</summary>
				<QueryBoundary
					query={releaseHistoryQuery}
					what="the release history"
					isEmpty={(data) => data.length === 0}
				>
					{#snippet empty()}
						<p class="text-sm text-muted">No releases found.</p>
					{/snippet}
					{#snippet children(history)}
						<div class="divide-y divide-line border-t border-line">
							{#each history as release (release.tag_name)}
								<details class="py-2">
									<summary class="cursor-pointer py-1 text-sm text-muted">
										<span class="font-mono text-base-content">{release.tag_name}</span>
										{#if release.prerelease}<span aria-hidden="true">
												&nbsp;·&nbsp;
											</span>pre-release{/if}
										{#if release.name && release.name !== release.tag_name}<span aria-hidden="true">
												&nbsp;·&nbsp;
											</span>{release.name}{/if}
										{#if release.published_at}<span aria-hidden="true">
												&nbsp;·&nbsp;
											</span>{formatDate(release.published_at)}{/if}
									</summary>
									{#if release.body}
										<SafeHtml
											markdown={release.body}
											class="release-notes-prose prose prose-sm mt-2 max-w-none"
										/>
									{/if}
									{#if outsideLink(release.html_url)}
										<a
											href={outsideLink(release.html_url)}
											target="_blank"
											rel="noopener noreferrer"
											class="link link-primary mt-2 inline-flex items-center gap-1 text-sm"
										>
											View on GitHub
											<ExternalLink class="size-3" aria-hidden="true" />
										</a>
									{/if}
								</details>
							{/each}
						</div>
					{/snippet}
				</QueryBoundary>
			</details>

			<p class="text-xs text-muted">
				This application uses Discogs’ API but is not affiliated with, sponsored or endorsed by
				Discogs. ‘Discogs’ is a trademark of Zink Media, LLC.
			</p>
		</SettingsRow>
		<SettingsRow block="support-development">
			{#snippet value()}
				<SettingsValue text="Ko-fi and GitHub Sponsors" />
			{/snippet}
			<p class="text-sm text-muted">
				DroppedNeedle is free. If you'd like to help with its development, you can give through
				Ko-fi or GitHub Sponsors.
			</p>
			<div class="flex flex-wrap gap-2">
				<Button
					variant="outline"
					size="sm"
					icon={KofiIcon}
					href={outsideLink('https://ko-fi.com/M4M41URGJO')}
					target="_blank"
					rel="noopener noreferrer"
				>
					Ko-fi
					<ExternalLink class="size-3.5" aria-hidden="true" />
				</Button>
				<Button
					variant="outline"
					size="sm"
					href={outsideLink('https://github.com/sponsors/HabiRabbu')}
					target="_blank"
					rel="noopener noreferrer"
				>
					<GitHubIcon class="size-4" />
					GitHub Sponsors
					<ExternalLink class="size-3.5" aria-hidden="true" />
				</Button>
			</div>
		</SettingsRow>
	</div>

	<SettingsPageBar {page} />
</div>
