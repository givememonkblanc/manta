# Manta community

한국어와 영어로 참여할 수 있습니다. 질문, 제안, 실험 결과를 모두 환영합니다. 코드를 작성하지 않아도 됩니다.

| I want to… | Where to start |
| --- | --- |
| Ask a question · 질문 | [Open a question](https://github.com/givememonkblanc/manta/issues/new?template=question.yml) with the component, the step and what you expected. |
| Share an experiment · 사용 사례 | [Show your work](https://github.com/givememonkblanc/manta/issues/new?template=showcase.yml) with a small example others can repeat. |
| Propose a feature · 기능 제안 | [Describe the problem](https://github.com/givememonkblanc/manta/issues/new?template=idea.yml) and an example of success. |
| Report a bug · 오류 신고 | [Send a reproduction](https://github.com/givememonkblanc/manta/issues/new?template=bug.yml) with the version, steps and result. |
| Submit code · 코드 기여 | [Read the contribution guide](CONTRIBUTING.md) and check the tests for the component. |

These links use the project's GitHub issue forms. If you are reading a local copy, the [form sources](.github/ISSUE_TEMPLATE/) also work as writing prompts.

## First experiment · 첫 실험

**Can an outage change where a request is allowed to go?**

1. Download the [offline routing playground](remora/docs/playground.html) and open the saved HTML in a browser. The controls switch between recorded runs with local mock providers.
2. Choose **Both**, **15%** and **Outage**. The first provider fails. The second succeeds. The customer ledger records a single simulated charge.
3. Switch only the region to **Korea**. The same failure now returns HTTP 503. Japan is outside the policy, so the request stops after one attempt and there is no charge.
4. Try **Japan** and **50%**. Which condition prevents the first dispatch? Check the [routing rules](remora/src/rules.rs) and share what you found.

실험실에서 **한국어**를 선택하고 허용 지역만 바꿔 보세요. 어떤 상황에서 요청이 차단됐는지, 몇 번 시도했고 과금 기록은 몇 건인지 함께 남기면 다른 사람이 실험을 재현할 수 있습니다.

## A small first contribution

Add a synthetic example to a copy of [the policy cases](remora/examples/cases.json). Use [the catalog](remora/examples/router.json) to predict which routes qualify. From the repository root, check your prediction with the offline planner.

```sh
cd remora
./remora plan examples/router.json examples/cases.json
```

A useful contribution can also be a translation fix, a confusing instruction with a clearer alternative, or a small test that explains a policy edge case.

## Keep examples safe

Use invented customer names and synthetic requests. Remove credentials, private prompts, personal data and real ledger entries from logs and screenshots. Mark results as simulated or live and describe the limits of the experiment. Report suspected vulnerabilities through the [private reporting instructions](SECURITY.md).

비밀 키, 개인 대화, 고객 데이터, 실제 원장은 공개하지 마세요. 사람을 존중하고, 의견이 다를 때는 재현할 수 있는 사례를 중심으로 이야기해 주세요.
