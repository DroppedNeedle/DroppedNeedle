import type { V3QueryOf } from '$lib/api/v3/endpoint';
import type { RequestKind } from './types';

type HistoryQuery = V3QueryOf<'/api/v3/requests/history'>;

export type HistoryRequester = NonNullable<HistoryQuery['requester']>;

// v3 names the kind filter `kind`.
export interface HistoryParams {
	page?: number;
	pageSize?: number;
	status?: string;
	sort?: string;
	kind?: RequestKind;
	requester?: HistoryRequester;
}

export function historyQuery(params: HistoryParams): V3QueryOf<'/api/v3/requests/history'> {
	const query: V3QueryOf<'/api/v3/requests/history'> = {};
	if (params.page !== undefined) query.page = params.page;
	if (params.pageSize !== undefined) query.page_size = params.pageSize;
	if (params.status) query.status = params.status;
	if (params.sort) query.sort = params.sort;
	if (params.kind) query.kind = params.kind;
	if (params.requester) query.requester = params.requester;
	return query;
}
