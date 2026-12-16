//! What a model costs, so that `ApiAgent` can stop before it spends more than `max_cost_usd`.

/// The date of the prices below (Anthropic's list prices for the Claude API).
pub const PRICES_AS_OF: &str = "2026-11-03";

/// A model's prices, in US dollars per million tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    /// Writing the prompt cache (5-minute entries).
    pub cache_write: f64,
    pub cache_read: f64,
    /// Above this many prompt tokens, every price is multiplied by the factor.
    pub long_prompt: Option<(u64, f64)>,
}

/// What one response used, as the API reports it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
}

impl Usage {
    /// Every prompt token, cached or not.
    pub fn prompt(&self) -> u64 {
        self.input_tokens + self.cache_creation_input_tokens + self.cache_read_input_tokens
    }
}

const PER_TOKEN: f64 = 1e-6;

impl Price {
    /// Input and output prices; the cache at 1.25x and 0.1x the input price.
    const fn standard(input: f64, output: f64) -> Self {
        Self {
            input,
            output,
            cache_write: input * 1.25,
            cache_read: input * 0.1,
            long_prompt: None,
        }
    }

    const fn cache_read(self, cache_read: f64) -> Self {
        Self { cache_read, ..self }
    }

    fn factor(&self, prompt: u64) -> f64 {
        match self.long_prompt {
            Some((threshold, factor)) if prompt > threshold => factor,
            _ => 1.0,
        }
    }

    /// The cost of a response.
    pub fn cost(&self, usage: &Usage) -> f64 {
        let factor = self.factor(usage.prompt());
        let millionths = usage.input_tokens as f64 * self.input
            + usage.cache_creation_input_tokens as f64 * self.cache_write
            + usage.cache_read_input_tokens as f64 * self.cache_read
            + usage.output_tokens as f64 * self.output;
        millionths * factor * PER_TOKEN
    }

    /// The most a prompt of `tokens` can cost: all of it written to the cache, the dearest way
    /// to send it.
    pub fn prompt_ceiling(&self, tokens: u64) -> f64 {
        let dearest = self.input.max(self.cache_write);
        tokens as f64 * dearest * self.factor(tokens) * PER_TOKEN
    }

    /// The price of one output token after a prompt of `prompt` tokens.
    pub fn output_token(&self, prompt: u64) -> f64 {
        self.output * self.factor(prompt) * PER_TOKEN
    }
}

/// A model molde knows: its price, and whether it takes an `effort` setting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Model {
    pub price: Price,
    pub effort: bool,
}

/// The models molde knows the price of. A model that is not here needs a price given to
/// `ApiAgent::with_price`, since without one the cost limit cannot be enforced.
pub fn model(id: &str) -> Option<Model> {
    let with_effort = |price| {
        Some(Model {
            price,
            effort: true,
        })
    };
    match id {
        "claude-fable-5-2" | "claude-mythos-5-2" => {
            with_effort(Price::standard(8.0, 40.0).cache_read(0.20))
        }
        "claude-fable-5-1" | "claude-mythos-5-1" => {
            with_effort(Price::standard(10.0, 50.0).cache_read(0.25))
        }
        "claude-fable-5" => with_effort(Price::standard(10.0, 50.0)),
        "claude-opus-5-5" => with_effort(Price::standard(4.0, 20.0).cache_read(0.20)),
        "claude-opus-5" | "claude-opus-4-8" | "claude-opus-4-7" | "claude-opus-4-6" => {
            with_effort(Price::standard(5.0, 25.0))
        }
        "claude-sonnet-5-5" => with_effort(Price::standard(2.0, 10.0).cache_read(0.10)),
        "claude-sonnet-5" => with_effort(Price::standard(2.0, 10.0)),
        "claude-sonnet-4-6" => with_effort(Price::standard(3.0, 15.0)),
        "claude-haiku-5-5" => with_effort(Price {
            long_prompt: Some((100_000, 5.0)),
            ..Price::standard(0.10, 0.50)
        }),
        "claude-haiku-4-5" => Some(Model {
            price: Price::standard(1.0, 5.0),
            effort: false,
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn costs_add_up_every_kind_of_token() {
        let price = model("claude-opus-5-5").unwrap().price;
        let usage = Usage {
            input_tokens: 1_000,
            cache_creation_input_tokens: 10_000,
            cache_read_input_tokens: 100_000,
            output_tokens: 2_000,
        };
        // 1000*4 + 10000*5 + 100000*0.2 + 2000*20, in millionths of a dollar.
        assert!(close(price.cost(&usage), 0.114));
        assert!(close(price.prompt_ceiling(1_000_000), 5.0));
        assert!(close(price.output_token(0), 20e-6));
        assert!(!model("claude-haiku-4-5").unwrap().effort);
        assert_eq!(model("gpt-x"), None);
        assert_eq!(model("claude-opus-5-5-20260401"), None);
    }

    #[test]
    fn long_prompts_cost_more_where_the_price_says_so() {
        let price = model("claude-haiku-5-5").unwrap().price;
        let short = Usage {
            input_tokens: 100_000,
            output_tokens: 1_000,
            ..Usage::default()
        };
        let long = Usage {
            input_tokens: 100_001,
            ..short
        };
        assert!(close(price.cost(&short), 0.0105));
        assert!(price.cost(&long) > 5.0 * 0.0105 - 1e-6);
        assert!(close(price.output_token(200_000), 2.5e-6));
    }
}
