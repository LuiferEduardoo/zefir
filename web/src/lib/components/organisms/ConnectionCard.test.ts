import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import type { ServiceConnection } from '../../api/types.ts';
import { i18n } from '../../i18n/i18n.svelte.ts';
import ConnectionCard from './ConnectionCard.svelte';

afterEach(() => {
	i18n.locale = 'en';
});

const connection: ServiceConnection = {
	scheme: 'postgresql',
	host: 'db',
	port: 5432,
	username: 'app',
	database: 'app',
	params: null,
	url: 'postgresql://app:<password>@db:5432/app',
	password_secret: 'POSTGRES_PASSWORD',
	url_secret: 'DB_URL'
};

describe('ConnectionCard', () => {
	it('shows the URL with its placeholder, the parts and the secrets', () => {
		const { body } = render(ConnectionCard, { props: { connection } });
		expect(body).toContain('postgresql://app:&lt;password>@db:5432/app');
		expect(body).toContain('db:5432');
		expect(body).toContain('service secret POSTGRES_PASSWORD');
		expect(body).toContain('The project secret DB_URL holds the full URL');
	});

	it('leaves out what the connection does not have', () => {
		const { body } = render(ConnectionCard, {
			props: {
				connection: { ...connection, username: null, database: null, password_secret: null, url_secret: null }
			}
		});
		expect(body).not.toContain('User');
		expect(body).not.toContain('DB_URL');
	});

	it('speaks Spanish', () => {
		i18n.locale = 'es';
		const { body } = render(ConnectionCard, { props: { connection } });
		expect(body).toContain('secreto de servicio POSTGRES_PASSWORD');
		expect(body).toContain('Host y puerto');
	});
});
