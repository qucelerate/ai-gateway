# Image generation

The gateway makes images from a text prompt at `/api/inference/v1/images/generations`, in OpenAI's shape. Models from OpenAI and Azure OpenAI (`gpt-image-1`, DALL·E), Google (Imagen and Gemini's image models) and Amazon Bedrock (Nova Canvas, Titan Image Generator) are served the same way.

```sh
curl "$GATEWAY_BASE_URL/api/inference/v1/images/generations" \
  -H "Authorization: Bearer $GATEWAY_API_KEY" \
  -H "Content-Type: application/json" \
  -H "Idempotency-Key: 9a4c2e7b-1d3f-4b8a-a6c5-2e0f9d1b7c34" \
  -d '{"model":"image-default","prompt":"A lighthouse at dusk, watercolour","size":"1024x1024"}'
```

The images come back inline, base64 in `data[].b64_json`; the gateway never returns links to fetch. To save the first one with `jq`:

```text
… | jq -r '.data[0].b64_json' | base64 -d > lighthouse.png
```

## Options

- `n`: how many images, 1 to 4 (default 1). DALL·E 3 and Gemini's image models make one per request.
- `size` and `quality`: one of the combinations the model name offers, in its provider's terms: `1024x1024` and `high` for OpenAI, an aspect ratio such as `16:9` and `1K` or `2K` for Google. Leave either out for the model name's default. A size written as an aspect ratio also matches an option in pixels of that ratio (`3:2` matches `1536x1024`); a size in pixels matches only itself. A combination not every deployment behind the model name offers is refused with `422 image_options_unsupported`; your administrator can tell you which it offers.
- `output_format`: `png` (default), `jpeg` or `webp`, where the model writes it; otherwise `422 image_options_unsupported`.
- `user`: an ID for the end user, as on chat.

A request the gateway cannot read (an empty or over-long prompt, `n` out of range) is refused with `422 image_request_invalid` and a `detail`.

## What it costs

Image models are priced one of two ways, set per deployment in the catalog:

- **Per image**, by size and quality (DALL·E, Imagen, Nova Canvas, Titan). Before the call the gateway holds the prompt's input bound plus `n` times the image price, and charges the images it returns.
- **By tokens** (`gpt-image-1`, Gemini's image models): text input and image output tokens. The gateway holds `n` times the most output tokens an image of that size and quality can take, and charges the tokens the provider reports.

`usage.images` counts the images charged. Traces keep the prompt and each image's type, size and SHA-256, never the image itself.
