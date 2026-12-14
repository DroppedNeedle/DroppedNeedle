/** Human-readable name for a download source key (`soulseek`, `usenet`, `deezer`, `plugin:<name>`). */
export function formatSourceName(source: string | null | undefined): string {
	if (!source) return '';
	if (source === 'soulseek') return 'Soulseek';
	if (source === 'usenet') return 'Usenet';
	if (source === 'deezer') return 'Deezer';
	return source.replace(/^plugin:/, '');
}
