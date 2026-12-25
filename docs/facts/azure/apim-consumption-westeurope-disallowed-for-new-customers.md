---
name: APIM Consumption creation in westeurope failed with RequestDisallowedByAzure
description: New APIM Consumption instances were disallowed in westeurope on this subscription; northeurope succeeded.
type: gotcha
verified: 2026-12-25
---

## The fact

Creating an APIM Consumption instance (`az apim create --sku-name Consumption -l westeurope`) failed with:

```text
(RequestDisallowedByAzure) Resource 'apim-skills-spike-8om902' was disallowed by Azure: The selected region is currently not accepting new customers: https://aka.ms/locationineligible.
```

Creating both the APIM Consumption instance and the Functions Flex Consumption app in `northeurope` succeeded.

## Why it matters

Defaulting Terraform variables or deployment docs to `westeurope` will fail on subscriptions subject to that regional restriction. Use `northeurope` (or another eligible EU region) as a known-working fallback.

## How this was verified

2026-12-25, running `az apim create --sku-name Consumption -l westeurope` (failed immediately) and then `-l northeurope` (succeeded in 2m13s).
