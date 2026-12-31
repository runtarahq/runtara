import { describe, expect, it } from 'vitest';
import { wasmSeal } from './seal-wasm';

// Public X-Wing (1216-byte) test vector key from seal's `vectors/envelope.json`.
const XWING_PUBLIC_KEY =
	'CBCIBpGdl5bOzFZZcseBgZrDb-OF-vFCxwhzocJ-VntSLjI9cXoU3xd_6SZ5mldOvjNZ1NNx7DQwZIggFZoLLjPMRYy9mSfI2MMeSgNMvmQKXvAFARSkpFCwnCQEMiFhTTAOk8yDWXxRkQeYaSDCmRMwuDwnYxIaKdQkzDOLhdNCInUgSPCevodhtyM7mIkwIwZ9jwMjl6ycWZQ577pNBgtM82eD0TSmOPoA05mQGNwNrQqEXuWqbTiSLKS5Twq158YvTgeUtFpNy7mMM1mU1Ji9mrBF17nIMICHz9sN4enOOuwY5PsautpZy-pXwjWK1llmESGkCKDK9ArDIwwiHSbEsYQXYutv3JUCQ-JyuXcWCwIa1fB02kWD57dq06ijugtpvlZpt3mm7-FFuxMTcwaVyEIAPtO6quOmGSQ6UUevB1tp1JpAZYCdY-UHtffBWWa9jpMoPkibvqgq3TzAfLFF4OgTK_YbIpHLGagaxfdVthrGMXs-depqOTFa3UrAUBhEUdk0POMUJIBOKgplLXIjvxfJi7gf46tj_tBiipyzTxzLygIDDNQFC6tUp-vIEcSH8llKMqoBi1m8JwubfEm8dHc822t3NEhc_2xaGnt0sulxPAPEd5A20gHPEbGaDITGTsWXHWAa3MW5rfl5R2mf20B8s-d_EpE7VcV-f2s72Ah5gwEM0Bm_MgImzWt98CEDAJsj4pwL5VV9pcYm6NI_NbMjCaO0_fK5jaggiKgkPJe2viap5_aF2qxr51YZTtEUxgWI2bZ-9McNRdvFooagBnqkxqZOKmWVvcabHrKr3mOqpYSp0spaV9OwzNm4dNID-3iFVzeulgABtJkFPVAG1zFag4IIMsmtTcS_2CYHJ1zAsDJ4o8jHiMxzTmcWgvqFhSiOVNY9khRC0mw6UDmpAPFp8eUb69qKVbgmtlyaG9bCb3gsZHYGpkJhhWkxZ1qmSJjNCMkkDYJ5qqFhUNUfF3dcW7W_kMIYrHV7fAgLvJxqKpxaJHOYHGwhQkqxy7ww9gUfH_bJZLchIXGM-jtmkrKddyWtTUXAmvHAN9etoKM0jcRF1Et8_3s_oQqpBGmAukhwY9W3CYWF10daP7q4l1SSxSS8skBNeGGPouGZ1XuUi_GEpja3qYqVzMBJc8m62EpcWnYPGmATg2K1qQKqJcxT5tBMwGMZANQNtJmVqdZQp-Rqu0e3x3PJxes6Y8cwqHmokazIVjUzs8FCszkQGIa3GfdAaJKoK2lOIVYJAdATEzKlazBku9d749UlpCc4TPphgVie3jgra5o1V1Ruk0oBO7OK2bBrD2adDSRorbocIGVTr-MZORkpT7EyGZVv8fYhSRpXGbqiyOoOomipiFoszxO26DsQMwidPaIUduaBlcOe1tjM8yBIWGysKww-EhZGORFN0mUX5-o4HEUDeHGHoqGfbBmLMdJHaOyAaawybqWiJdg_ChrByfUVAecD80ihKiR-aiSPpWA1cKBTUwAioudUshIqGqwtIKWJDMqXB5WzveHI3SK8dKgafr_RL6SCZNuFqEt8EMNtcnFKYrPsx_Hv-nRcm6CiUmMEU7i9YScGIPtsbd6rpj4hrMw1qCl8WsmbWsValX-vNg';

describe('seal-wasm in the browser', () => {
	it('loads, refuses an offer that is not a real key, and never echoes the secret', async () => {
		const offer = {
			public_key: 'not-a-key',
			kid: 'k1',
			keyset: 'connections',
			item: 'new',
			field: 'secrets',
			policy: null
		};
		const err = await wasmSeal(offer, { token: 'super-secret-value' }).then(
			() => null,
			(e: unknown) => e
		);
		expect(err).not.toBeNull();
		expect(String(err)).not.toContain('super-secret-value');
	});

	it('seals secrets under a valid X-Wing public key and policy into a fresh HPKE v2 envelope without leaking plaintext', async () => {
		const secretValue = 'sk_live_very_secret_token_987654';
		const offer = {
			public_key: XWING_PUBLIC_KEY,
			kid: 'k1',
			keyset: 'connections',
			item: 'conn_1',
			field: 'secrets',
			policy: {
				rules: [
					{
						destination: { scheme: 'https', host: 'api.example.com' },
						inject: { header: { name: 'Authorization', format: 'Bearer {}' } }
					}
				]
			}
		};

		const env1 = await wasmSeal(offer, { token: secretValue });
		const env2 = await wasmSeal(offer, { token: secretValue });

		expect(env1).toMatchObject({
			v: 2,
			kid: 'k1',
			keyset: 'connections'
		});
		expect(typeof env1.enc).toBe('string');
		expect((env1.enc as string).length).toBeGreaterThan(0);
		expect(typeof env1.ct).toBe('string');
		expect((env1.ct as string).length).toBeGreaterThan(0);

		expect(env1.enc).not.toBe(env2.enc);
		expect(env1.ct).not.toBe(env2.ct);

		const serialized = JSON.stringify(env1);
		expect(serialized).not.toContain(secretValue);
		expect(serialized).not.toContain('"token"');
	});

	it('seals secrets under an inject.query policy into a fresh HPKE v2 envelope without leaking plaintext', async () => {
		const secretValue = 'sk_live_query_param_secret_123456';
		const offer = {
			public_key: XWING_PUBLIC_KEY,
			kid: 'k1',
			keyset: 'connections',
			item: 'conn_query_1',
			field: 'secrets',
			policy: {
				rules: [
					{
						destination: { scheme: 'https', host: 'api.example.com' },
						inject: { query: { name: 'api_key' } }
					}
				]
			}
		};

		const env1 = await wasmSeal(offer, { api_key: secretValue });
		const env2 = await wasmSeal(offer, { api_key: secretValue });

		expect(env1).toMatchObject({
			v: 2,
			kid: 'k1',
			keyset: 'connections'
		});
		expect(typeof env1.enc).toBe('string');
		expect((env1.enc as string).length).toBeGreaterThan(0);
		expect(typeof env1.ct).toBe('string');
		expect((env1.ct as string).length).toBeGreaterThan(0);

		expect(env1.enc).not.toBe(env2.enc);
		expect(env1.ct).not.toBe(env2.ct);

		const serialized = JSON.stringify(env1);
		expect(serialized).not.toContain(secretValue);
		expect(serialized).not.toContain('"api_key"');
	});
});
