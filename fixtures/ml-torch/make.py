"""Builds tiny-highlighter.zip: a TorchScript sentence-highlighting model that is small
enough to keep in the tree, in the layout the stock model uses (model.pt, tokenizer.json).

The model marks a context sentence relevant when one of its tokens is also a token of the
question. That is not what the stock model learned, but it has the same signature
(input_ids, attention_mask, token_type_ids, sentence_ids -> the relevant sentence
indices), so it exercises the same path: tokenizer pair encoding, sentence tagging and the
forward call. Run with torch and tokenizers installed.
"""
import json
import zipfile

import torch
from tokenizers import Tokenizer, models, normalizers, pre_tokenizers, processors

WORDS = (
    "the sky is blue grass green apples are red what colour of a sea deep dark "
    "sun bright yellow moon pale white snow cold fire hot and . ? , where"
).split()


class Highlighter(torch.nn.Module):
    def forward(self, input_ids: torch.Tensor, attention_mask: torch.Tensor,
                token_type_ids: torch.Tensor, sentence_ids: torch.Tensor) -> torch.Tensor:
        ids = input_ids.reshape(-1)
        mask = attention_mask.reshape(-1)
        types = token_type_ids.reshape(-1)
        sentences = sentence_ids.reshape(-1)
        question = ids[(types == 0) & (mask == 1) & (ids > 3)]
        hit = (ids.unsqueeze(-1) == question.unsqueeze(0)).any(dim=-1)
        picked = sentences[hit & (sentences >= 0) & (types == 1)]
        return torch.unique(picked)


def tokenizer() -> Tokenizer:
    vocab = {"[PAD]": 0, "[UNK]": 1, "[CLS]": 2, "[SEP]": 3}
    for w in WORDS:
        vocab.setdefault(w, len(vocab))
    t = Tokenizer(models.WordLevel(vocab, unk_token="[UNK]"))
    t.normalizer = normalizers.Lowercase()
    t.pre_tokenizer = pre_tokenizers.BertPreTokenizer()
    t.post_processor = processors.TemplateProcessing(
        single="[CLS] $A [SEP]",
        pair="[CLS] $A [SEP] $B:1 [SEP]:1",
        special_tokens=[("[CLS]", 2), ("[SEP]", 3)],
    )
    return t


if __name__ == "__main__":
    torch.jit.script(Highlighter()).save("model.pt")
    tokenizer().save("tokenizer.json")
    with zipfile.ZipFile("tiny-highlighter.zip", "w", zipfile.ZIP_DEFLATED) as z:
        z.write("model.pt")
        z.write("tokenizer.json")
    print(json.dumps({"vocab": len(tokenizer().get_vocab())}))
