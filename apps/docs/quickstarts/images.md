# Images

A chat request can show the model images. Send a user message's `content` as an array of **content parts**, text and images in the order the model should read them, in OpenAI's shape:

```sh
curl "$GATEWAY_BASE_URL/api/inference/v1/chat/completions" \
  -H "Authorization: Bearer $GATEWAY_API_KEY" \
  -H "Content-Type: application/json" \
  -H "Idempotency-Key: 6f1d2a8e-3c4b-4e5f-9a0b-1c2d3e4f5a6b" \
  -d '{"model":"chat-default","messages":[{"role":"user","content":[{"type":"text","text":"What colour is this pixel?"},{"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="}}]}]}'
```

The image here is a one-pixel PNG. A photo is too large to pass to `curl` as an argument, so write the request to a file and send that. `printf` is built into the shell, so the image never goes on a command line:

```sh
printf '{"model":"chat-default","messages":[{"role":"user","content":[{"type":"text","text":"What is in this picture?"},{"type":"image_url","image_url":{"url":"data:image/jpeg;base64,%s"}}]}]}' \
  "$(base64 < photo.jpg | tr -d '\n')" > request.json
curl "$GATEWAY_BASE_URL/api/inference/v1/chat/completions" \
  -H "Authorization: Bearer $GATEWAY_API_KEY" \
  -H "Content-Type: application/json" \
  -H "Idempotency-Key: 0b7e9c1d-2f4a-4d6b-8e3f-5a1c9d7b2e60" \
  --data-binary @request.json
```

The client libraries have an image helper that takes the bytes and does this for you.

The answer is an ordinary chat response; streaming works the same way.

## What an image may be

- **Inline only.** An image is a base64 `data:` URL. The gateway never fetches a URL for you, so an `http(s)` URL is refused: download the image yourself and send its bytes.
- **PNG, JPEG, GIF or WebP**, and the type the URL declares must match the bytes.
- **Up to 3.75 MB** decoded and **8,000 pixels** on a side; up to **20 images** in a request. The request body as a whole must also fit the gateway's limit, 20 MiB unless the operator changed it.
- **On user messages.** System, assistant and tool messages carry text.
- `detail` (`auto`, `low` or `high`) is passed to OpenAI-family providers and ignored by the others.

A part the gateway cannot read is refused with `422 chat_content_invalid`, and `detail` says what was wrong.

## Which models take images

Each chat deployment in the catalog says whether it reads images, and a model name takes images only if every deployment it routes to does. A request with an image to one that does not is refused with `422 images_unsupported`. The gateway never drops an image and answers without it. Administrators set **Images** on a deployment's chat operation in the console's catalog.

## What it costs

The provider bills an image as input tokens. Before the call, the gateway reserves budget for each image by its size, at what the provider that counts images most heavily (OpenAI's `gpt-4o-mini`) would count: 2,833 tokens plus 5,667 for each 512-pixel tile, up to 48,169 per image, or 2,833 with `detail` `low`; or, where it is larger, one token per 512 pixels plus 2,560, up to 32,768. That is more than any provider counts for it. The request then settles at the tokens the provider reports.

Traces record each image's type, size and SHA-256, never the image itself.
