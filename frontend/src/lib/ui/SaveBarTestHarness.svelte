<script lang="ts">
	import SaveBar from './SaveBar.svelte';

	interface Props {
		dirty?: boolean;
		tone?: 'primary' | 'warning';
		sticky?: boolean;
		playerVisible?: boolean;
		customBottom?: string;
		saveLabel?: string;
		onsave?: () => void;
		ondiscard?: () => void;
	}

	let {
		dirty = true,
		tone = 'primary',
		sticky = true,
		playerVisible = false,
		customBottom,
		saveLabel = 'Save',
		onsave = () => {},
		ondiscard
	}: Props = $props();
</script>

<div
	class:droppedneedle-player-visible={playerVisible}
	style:--dn-savebar-bottom={customBottom}
	data-testid="savebar-host"
>
	<SaveBar {dirty} {tone} {sticky} {saveLabel} {onsave} {ondiscard} />
</div>
