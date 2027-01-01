import type { PageLoad } from './$types';
export const load: PageLoad = ({ url }) => ({ query: url.searchParams.get('q') ?? '' });
