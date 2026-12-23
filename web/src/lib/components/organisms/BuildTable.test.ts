import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import type { Build } from '../../api/types.ts';
import { i18n } from '../../i18n/i18n.svelte.ts';
import BuildTable from './BuildTable.svelte';

afterEach(() => {
	i18n.locale = 'en';
});

const build: Build = {
	id: 'build-123456789',
	service_id: 's1',
	status: 'failed',
	trigger: 'push',
	commit: { sha: '0123456789abcdef', short_sha: '0123456789ab', message: 'feat: login\n\nbody', author: 'Ada' },
	branch: 'main',
	deploy: true,
	image: 'zefir-build/shop/web:0123456789ab',
	image_id: null,
	release_id: null,
	rollout_id: null,
	error: 'exit code 1',
	created_at: 1000,
	started_at: 2000,
	finished_at: 5000
};

describe('BuildTable', () => {
	it('shows the status, the commit and links the build page with its service', () => {
		const { body } = render(BuildTable, {
			props: { builds: [build], repository: 'acme/web', service: { project: 'shop', name: 'web' } }
		});
		expect(body).toContain('/builds/build-123456789?project=shop&amp;service=web');
		expect(body).toContain('href="https://github.com/acme/web/commit/0123456789abcdef"');
		expect(body).toContain('0123456789ab');
		expect(body).toContain('feat: login');
		expect(body).not.toContain('body</div>');
		expect(body).toContain('by Ada');
		expect(body).toContain('Failed');
		expect(body).toContain('exit code 1');
		expect(body).toContain('zefir-build/shop/web:0123456789ab');
		expect(body).toContain('>push<');
		expect(body).not.toContain('Redeploy this commit');
	});

	it('offers to redeploy a commit when asked to', () => {
		const { body } = render(BuildTable, { props: { builds: [{ ...build, status: 'building' }], onRedeploy: () => {} } });
		expect(body).toContain('Redeploy this commit');
		expect(body).toContain('Building');
		expect(body).toContain('/builds/build-123456789"');
	});

	it('renders the empty state', () => {
		expect(render(BuildTable, { props: { builds: [] } }).body).toContain('No builds yet.');
	});
});

describe('BuildTable in Spanish', () => {
	it('translates the headers, the status and the actions', () => {
		i18n.locale = 'es';
		const { body } = render(BuildTable, { props: { builds: [{ ...build, status: 'cancelled' }], onRedeploy: () => {} } });
		expect(body).toContain('>Construcción<');
		expect(body).toContain('>Estado<');
		expect(body).toContain('Cancelado');
		expect(body).toContain('por Ada');
		expect(body).toContain('Volver a desplegar este commit');
		expect(render(BuildTable, { props: { builds: [] } }).body).toContain('Aún no hay construcciones.');
	});
});
