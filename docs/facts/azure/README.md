# Azure

Verified behaviour of Azure Functions Flex Consumption and Azure API Management (APIM) Consumption as the host of serverless-skills.

Belongs here: APIM policy and gateway behaviour, Flex Consumption custom-handler startup and lockdown behaviour, header rewriting, and regional availability gotchas observed against live Azure resources.
Does not belong here: Entra ID app registration steps (`../../documents/operations/entra-id.md`), AWS Lambda behaviour (`../aws-lambda/`), or production Terraform docs.

## Notes

- [easy-auth-v2-blocks-direct-flex-consumption-bypass.md](easy-auth-v2-blocks-direct-flex-consumption-bypass.md) — block direct `*.azurewebsites.net` access behind APIM Consumption
- [apim-host-override-returns-404-from-flex-consumption.md](apim-host-override-returns-404-from-flex-consumption.md) — why overriding `Host` breaks OAuth metadata and `bundle://<name>` without a custom domain
- [flex-consumption-custom-handler-starts-under-30s.md](flex-consumption-custom-handler-starts-under-30s.md) — measured startup latency vs the 30 s custom-handler cap
- [apim-validate-jwt-401-omits-www-authenticate-header.md](apim-validate-jwt-401-omits-www-authenticate-header.md) — what clients see from APIM on `/mcp` before login and which clients passed
- [apim-consumption-westeurope-disallowed-for-new-customers.md](apim-consumption-westeurope-disallowed-for-new-customers.md) — why spike resources moved from `westeurope` to `northeurope`
