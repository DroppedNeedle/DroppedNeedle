<!--
	Customize sheet > Artwork tab: embedded/external cover formats and maximum
	sizes, never-replace-with-smaller, decoupled archive cover, and local cover
	filename patterns.
-->
<script lang="ts">
	import type { ArtworkManagementSettings } from '$lib/features/library-management/queries/types';
	import Card from '$lib/ui/Card.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextAreaField from '$lib/ui/TextAreaField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { lines } from './managementProfileLists';

	interface Props {
		artwork: ArtworkManagementSettings;
	}

	let { artwork = $bindable() }: Props = $props();

	const artworkFormats: Array<{
		value: ArtworkManagementSettings['embedded_format'];
		label: string;
	}> = [
		{ value: 'original', label: 'Original' },
		{ value: 'jpeg', label: 'JPEG' },
		{ value: 'png', label: 'PNG' },
		{ value: 'webp', label: 'WebP' }
	];
</script>

<div class="space-y-5 pt-4">
	<Card as="section" variant="bordered" padding="md">
		<h3 class="text-sm font-semibold">Artwork format and sizing</h3>
		<p class="mt-0.5 text-xs text-muted">
			Set maximum size to 0 to keep the original image dimensions.
		</p>
		<div class="mt-3 grid gap-3 sm:grid-cols-2">
			<SelectField
				label="Embedded cover format"
				options={artworkFormats}
				bind:value={artwork.embedded_format}
			/>
			<NumberField
				label="Embedded maximum size (px)"
				min={0}
				max={20000}
				bind:value={artwork.embedded_maximum_size}
			/>
			<SelectField
				label="Folder cover format"
				options={artworkFormats}
				bind:value={artwork.external_format}
			/>
			<NumberField
				label="Folder cover maximum size (px)"
				min={0}
				max={20000}
				bind:value={artwork.external_maximum_size}
			/>
		</div>
		<div class="mt-4 space-y-3 border-t border-line pt-4">
			<ToggleRow
				label="Never replace with smaller artwork"
				description="Keep existing artwork when the candidate has lower resolution."
				bind:checked={artwork.never_replace_with_smaller}
			/>
			<ToggleRow
				label="Use edition's archive cover"
				description="Use Cover Art Archive's front cover for the accepted MusicBrainz edition (works with embedded or folder cover). Any replaced cover.jpg goes to the recycle bin."
				disabled={!artwork.embedded_enabled && !artwork.external_enabled}
				bind:checked={
					() => artwork.use_edition_cover ?? false,
					(on) => {
						artwork.use_edition_cover = on;
					}
				}
			/>
			<TextAreaField
				label="Local cover filename patterns (one per line)"
				help="Existing files matching these patterns count as an album cover."
				mono
				rows={4}
				value={artwork.local_file_patterns.join('\n')}
				oninput={(text) => {
					artwork.local_file_patterns = lines(text);
				}}
			/>
		</div>
	</Card>
</div>
