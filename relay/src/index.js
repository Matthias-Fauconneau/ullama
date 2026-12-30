// Minimal Cloudflare Worker relay for Ullama.
// Holds your OpenRouter (and optional Gemini) API key in encrypted Worker secrets
// so the Android app needs zero API-key setup.
//
// Required secret:
//   npx wrangler secret put OPENROUTER_API_KEY
// Optional secrets:
//   npx wrangler secret put GEMINI_API_KEY
//   npx wrangler secret put APP_TOKEN   (optional shared header check: X-Ullama-Token)

const CORS_HEADERS = {
  "Access-Control-Allow-Origin": "*",
  "Access-Control-Allow-Methods": "POST, OPTIONS",
  "Access-Control-Allow-Headers": "Content-Type, X-Ullama-Token",
};

function jsonResponse(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json", ...CORS_HEADERS },
  });
}

function openAiMessagesToGemini(messages) {
  let systemInstruction = null;
  const contents = [];
  for (const message of messages) {
    if (!message || typeof message !== "object") continue;
    if (message.role === "system") {
      if (typeof message.content === "string") {
        systemInstruction = { parts: [{ text: message.content }] };
      }
      continue;
    }
    const role = message.role === "assistant" ? "model" : "user";
    const parts = [];
    if (typeof message.content === "string") {
      parts.push({ text: message.content });
    } else if (Array.isArray(message.content)) {
      for (const part of message.content) {
        if (!part || typeof part !== "object") continue;
        if (part.type === "text" && typeof part.text === "string") {
          parts.push({ text: part.text });
        } else if (part.type === "image_url" && part.image_url && typeof part.image_url.url === "string") {
          const match = /^data:([^;]+);base64,(.+)$/.exec(part.image_url.url);
          if (match) {
            parts.push({ inline_data: { mime_type: match[1], data: match[2] } });
          }
        }
      }
    }
    if (parts.length > 0) {
      contents.push({ role, parts });
    }
  }
  return { systemInstruction, contents };
}

async function callGeminiFallback(env, messages, temperature) {
  const model = env.GEMINI_MODEL || "gemini-3.5-flash-lite";
  const { systemInstruction, contents } = openAiMessagesToGemini(messages);
  const body = {
    contents,
    generationConfig: { temperature },
  };
  if (systemInstruction) {
    body.systemInstruction = systemInstruction;
  }
  const endpoint = `https://generativelanguage.googleapis.com/v1beta/models/${encodeURIComponent(model)}:generateContent?key=${encodeURIComponent(env.GEMINI_API_KEY)}`;
  const response = await fetch(endpoint, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  const text = await response.text();
  if (!response.ok) {
    return new Response(text, {
      status: response.status,
      headers: { "Content-Type": "application/json", ...CORS_HEADERS },
    });
  }
  let data;
  try {
    data = JSON.parse(text);
  } catch {
    return jsonResponse({ error: "Invalid JSON from Gemini" }, 502);
  }
  const parts = data?.candidates?.[0]?.content?.parts;
  const content = Array.isArray(parts)
    ? parts.map((part) => (typeof part?.text === "string" ? part.text : "")).join("")
    : "";
  if (!content) {
    return jsonResponse({ error: "Gemini returned no text content" }, 502);
  }
  return jsonResponse({
    model,
    choices: [{ message: { role: "assistant", content } }],
  });
}

export default {
  async fetch(request, env) {
    if (request.method === "OPTIONS") {
      return new Response(null, { status: 204, headers: CORS_HEADERS });
    }
    const url = new URL(request.url);
    if (url.pathname === "/health" && request.method === "GET") {
      return jsonResponse({
        ok: true,
        openrouterConfigured: Boolean(env.OPENROUTER_API_KEY),
        geminiConfigured: Boolean(env.GEMINI_API_KEY),
      });
    }
    if (url.pathname !== "/v1/chat/completions" || request.method !== "POST") {
      return jsonResponse({ error: "Not found" }, 404);
    }

    if (env.APP_TOKEN) {
      const token = request.headers.get("X-Ullama-Token") || "";
      if (token !== env.APP_TOKEN) {
        return jsonResponse({ error: "Unauthorized" }, 401);
      }
    }

    let payload;
    try {
      payload = await request.json();
    } catch {
      return jsonResponse({ error: "Invalid JSON body" }, 400);
    }

    const messages = Array.isArray(payload.messages) ? payload.messages : null;
    if (!messages || messages.length === 0 || messages.length > 8) {
      return jsonResponse({ error: "Invalid messages array" }, 400);
    }

    const temperature = typeof payload.temperature === "number" ? payload.temperature : 0.2;
    const bodyText = JSON.stringify({
      model: payload.model || env.OPENROUTER_MODEL || "openrouter/free",
      messages,
      temperature,
    });
    const maxBodyBytes = Number(env.MAX_SOURCE_CHARS || 60000) + Number(env.MAX_PROMPT_CHARS || 2000) + 16384;
    if (bodyText.length > maxBodyBytes * 8) {
      return jsonResponse({ error: "Request too large" }, 413);
    }

    if (!env.OPENROUTER_API_KEY && !env.GEMINI_API_KEY) {
      return jsonResponse({ error: "No upstream API key configured" }, 500);
    }

    if (env.OPENROUTER_API_KEY) {
      try {
        const upstream = await fetch("https://openrouter.ai/api/v1/chat/completions", {
          method: "POST",
          headers: {
            Authorization: `Bearer ${env.OPENROUTER_API_KEY}`,
            "Content-Type": "application/json",
            "HTTP-Referer": "https://github.com/Matthias-Fauconneau/ullama",
            "X-Title": "Ullama",
          },
          body: bodyText,
        });
        if (upstream.ok || !env.GEMINI_API_KEY) {
          const responseText = await upstream.text();
          return new Response(responseText, {
            status: upstream.status,
            headers: { "Content-Type": "application/json", ...CORS_HEADERS },
          });
        }
        console.warn(`OpenRouter returned HTTP ${upstream.status}; falling back to Gemini`);
      } catch (err) {
        if (!env.GEMINI_API_KEY) {
          return jsonResponse({ error: `OpenRouter request failed: ${String(err)}` }, 502);
        }
        console.warn(`OpenRouter request failed (${String(err)}); falling back to Gemini`);
      }
    }

    return callGeminiFallback(env, messages, temperature);
  },
};
