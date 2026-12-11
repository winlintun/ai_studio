
1. **အရေးကြီးဆုံး workflow ကို end-to-end စမ်းမယ်** — chat → tool approval → file change → verifier/test → diff review။
2. **မလွယ်ကူတဲ့အခြေအနေတွေကို စမ်းမယ်** — provider ပြတ်တောက်ခြင်း၊ cancel လုပ်ခြင်း၊ app ပြန်ဖွင့်ခြင်း၊ workspace ပြောင်းခြင်း၊ tool အမှားဖြစ်ခြင်း။
3. **ပြန်ဖြစ်လွယ်တဲ့ bug တွေကို regression test (回歸測試) နဲ့ကာမယ်**။
4. **Clean machine မှာ release build/install/update လုပ်ပြီး config နဲ့ session data မပျက်ကြောင်း အတည်ပြုမယ်**။
5. ဒီစမ်းသပ်မှုတွေက ပြဿနာမတွေ့တော့မှ၊ ကိုယ်တိုင်သုံးရင်း ထပ်ခါထပ်ခါကြုံတဲ့အခက်အခဲအပေါ် အခြေခံပြီး feature အသစ်ထည့်မယ်။

