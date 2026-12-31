import { redirect } from '@sveltejs/kit';
import type { PageLoad } from './$types';
import { legacyUiRedirectTarget } from './redirect';

export const load: PageLoad = ({ params, url }) => {
	redirect(302, legacyUiRedirectTarget(params.rest, url));
};
