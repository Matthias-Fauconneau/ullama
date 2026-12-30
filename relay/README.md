# Ullama Relay (Cloudflare Worker)

Tiny zero-sleep free relay so kids using Ullama never have to set up API keys.

## Free tier
- **Cloudflare Workers:** 100,000 requests/day (~3M/month), encrypted secrets, no cold-start sleep.

## Deploy

```bash
cd relay
npx wrangler login
npx wrangler secret put OPENROUTER_API_KEY
npx wrangler deploy
```

Optional:
- Restrict requests with a shared app header:
  ```bash
  npx wrangler secret put APP_TOKEN
  ```
- Add a Gemini backup key:
  ```bash
  npx wrangler secret put GEMINI_API_KEY
  ```

Verify:
```bash
curl https://<your-worker>.workers.dev/health
```
