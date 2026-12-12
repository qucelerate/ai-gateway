"""A client for the Gateway inference API, contract 1.0.0.

    from qucelerate_ai_gateway import Client

    with Client("https://gateway.example.com", api_key) as client:
        response = client.chat("chat-default", [{"role": "user", "content": "Say hello."}])
        print(response.content)

The client is a transport wrapper: authorization, budgets, routing and
settlement stay on the gateway. Every inference call sends an Idempotency-Key
(generated unless you pass one) and retries automatically only when the gateway refused
the request before reserving anything.
"""

__version__ = "2026.12.17"

from ._async import AsyncChatStream, AsyncClient  # noqa: E402
from ._base import realtime_subprotocols  # noqa: E402
from ._client import ChatStream, Client  # noqa: E402
from ._errors import (  # noqa: E402
    ConfigError,
    DecodeError,
    GatewayError,
    HTTPError,
    ProblemError,
    ProtocolError,
    StreamError,
    TransportError,
)
from ._types import (  # noqa: E402
    Batch,
    BatchCounts,
    BatchList,
    BrowserClientSecret,
    ChatResponse,
    Choice,
    ChoiceDelta,
    ChoiceFinished,
    Embedding,
    EmbeddingResponse,
    FileObject,
    GeneratedImage,
    ImageContentPart,
    ImageGenerationResponse,
    InputAudioContentPart,
    JsonSchemaFormat,
    Message,
    MessageResponse,
    RealtimeClientSecret,
    ReasoningEffort,
    ResponseCompleted,
    ResponseStarted,
    SafetyAnnotation,
    SpeechResponse,
    StreamEvent,
    TextContentPart,
    Tool,
    ToolCall,
    ToolCallDelta,
    TranscriptionResponse,
    Usage,
    UsageReport,
    image_data_url,
)

__all__ = [
    "AsyncChatStream", "AsyncClient", "Batch", "BatchCounts", "BatchList", "BrowserClientSecret",
    "ChatResponse", "ChatStream", "Choice", "ChoiceDelta", "ChoiceFinished", "Client", "ConfigError",
    "DecodeError", "Embedding", "EmbeddingResponse", "FileObject", "GatewayError", "GeneratedImage",
    "HTTPError", "ImageContentPart", "ImageGenerationResponse", "InputAudioContentPart", "JsonSchemaFormat",
    "Message", "MessageResponse", "ProblemError", "ProtocolError", "RealtimeClientSecret", "ReasoningEffort",
    "ResponseCompleted", "ResponseStarted", "SafetyAnnotation", "SpeechResponse", "StreamError",
    "StreamEvent", "TextContentPart", "Tool", "ToolCall", "ToolCallDelta", "TranscriptionResponse",
    "TransportError", "Usage", "UsageReport", "__version__", "image_data_url", "realtime_subprotocols",
]
