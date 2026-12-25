---
name: Overriding Host to the APIM gateway hostname returns 404 from Flex Consumption
description: Why BaseUrl::from_headers cannot read the public *.azure-api.net host from Host without a custom domain, and the X-Forwarded-Host workaround.
type: gotcha
verified: 2026-12-25
---

## The fact

On Azure Functions Flex Consumption behind APIM Consumption:

- **Default (no APIM header policy):** APIM rewrites `Host` to the backend hostname (`<func>.azurewebsites.net`). `X-Forwarded-Proto` is already `https`. `GET /.well-known/oauth-protected-resource`, `GET /.well-known/oauth-authorization-server`, and `GET /bundle/<name>` all see the Function App hostname instead of the public APIM hostname.
- **Overriding `Host`:** Setting `<set-header name="Host" exists-action="override"><value>@(context.Request.OriginalUrl.Host)</value></set-header>` causes the Azure Functions frontend to return **`HTTP/1.1 404 Site Not Found` (`Microsoft Azure Web App - Error 404`)** because `<apim>.azure-api.net` is not a bound custom domain on the Function App.
- **Setting `X-Forwarded-Host` (works):** Setting:

  ```xml
  <set-header name="X-Forwarded-Host" exists-action="override">
    <value>@(context.Request.OriginalUrl.Host)</value>
  </set-header>
  <set-header name="X-Forwarded-Proto" exists-action="override">
    <value>@(context.Request.OriginalUrl.Scheme)</value>
  </set-header>
  ```

  keeps `Host` as `<func>.azurewebsites.net`, returns `200 OK`, and delivers `X-Forwarded-Host: <apim>.azure-api.net` and `X-Forwarded-Proto: https` to the custom handler. Using `exists-action="override"` prevents client spoofing of `X-Forwarded-Host`.

## Why it matters

`BaseUrl::from_headers` in `crates/core/src/http.rs` reads only `X-Forwarded-Proto` and `Host`. Without a custom domain bound to both APIM and the Function App, the Azure runtime (`crates/azure`) cannot derive the public `*.azure-api.net` URL from `Host` alone; it must either read `X-Forwarded-Host` (set with `exists-action="override"` in APIM) or use an explicit `PUBLIC_BASE_URL`.

## How this was verified

2026-12-25, against APIM Consumption (`apim-skills-spike-8om902.azure-api.net`) forwarding to Flex Consumption (`func-skills-spike-8om902.azurewebsites.net`):

```bash
curl -sS -D - "https://apim-skills-spike-8om902.azure-api.net/.well-known/oauth-protected-resource"
curl -sS -D - "https://apim-skills-spike-8om902.azure-api.net/.well-known/oauth-authorization-server"
curl -sS -D - "https://apim-skills-spike-8om902.azure-api.net/bundle/test-skill"
```

- Baseline: echoed `host: func-skills-spike-8om902.azurewebsites.net`, `X-Forwarded-Proto: https`.
- With `Host` override: `HTTP/1.1 404 Site Not Found` (`Microsoft Azure Web App - Error 404`).
- With `X-Forwarded-Host` override: `200 OK`, echoed `X-Forwarded-Host: apim-skills-spike-8om902.azure-api.net`, `X-Forwarded-Proto: https`, `host: func-skills-spike-8om902.azurewebsites.net`.
