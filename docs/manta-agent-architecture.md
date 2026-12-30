# Manta AI 에이전트 설계안

2026-12-20 · 네이티브 Core 기준 · 아래 조사 수치와 코드 위치는 설계 시점의 기준선이다.

> **구현 현황** · [사용법과 설정](../README.md#native-tool-graphs-and-failure-handling) · [원장](../crates/core/src/agent/ledger.rs) · [공유 예산](../crates/core/src/agent/budget.rs) · [요약 복구 시험](../eval/probe-graph-compaction.py) · [권한 및 예산 시험](../eval/probe-agent-guardrails.py)
>
> 파일 세션 원장, 단일 쓰기 잠금, 재개 ID, 종료 판정, ACP와 Hub 건별 승인, 읽기 병렬 한도, 토큰 및 시도 예산, Reef v2를 연결했다. 입력 변경은 호출자가 지정하는 읽기 그래프에서 처리한다. 파일 산출물 전달은 `write_file → read_file`에 한정한다. 보드·SDK 자동 감지, 임의의 외부 효과 증명, 모델별 금액 정산은 보장하지 않는다. 아래 5절의 실패 기록은 변경 전 측정으로 보존한다.

## 1. 전체 구성과 결정 권한

```mermaid
flowchart TB
  U["사용자<br/>CLI · IDE · Fin · Hub"] <-->|"목표 · 승인 · 결과"| A
  A["Manta Core · 실행 제어기<br/>인수 조건 · 예산 · 상태 전이"]
  A <-->|"관측과 제안"| C["문맥 구성<br/>작업 상태 · 코드 · 도구"]
  C <--> S["Manta Serve<br/>추론 라우팅 · 대기열"]
  S <--> L["LLM<br/>계획 · 행동 · 답변 후보"]
  A --> P["계획 검증과 DAG<br/>입력 · 의존성 · 자원"]
  P --> G["실행 직전 정책 검사<br/>현재 권한 · 승인 · 기한"]
  G -->|허용| X["도구 실행기<br/>변경 의도 기록 · 취소"]
  X <-->|호출과 관측| T["파일 · 셸 · MCP<br/>하위 에이전트 · Hub 장치"]
  X --> V["독립 검증기<br/>인수 조건 · 실제 변경"]
  V -->|판정 근거| A
  A <-->|"복원과 저장"| J[("실행 원장<br/>계획 · 시도 · 증거")]
  J -.->|비동기 지표| R["Reef<br/>LLMOps · AgentOps"]
  R -.-> E["오프라인 평가<br/>회귀 사례 · 다음 버전"]
  classDef control fill:#e4efff,stroke:#4474a7,color:#16375d
  classDef data fill:#fff2db,stroke:#b47c29,color:#593812
  class A,P,G,X,V control
  class J,R data
```

**하나의 실행 책임자는 Core다.** 사용자는 목표와 허용 범위를 정한다. 모델은 행동을 제안한다. Core가 승인, 실행, 중단, 재개와 완료를 판정한다. Serve는 추론을 담당한다. Reef는 관측과 평가를 담당한다. Reef가 지연돼도 실행 원장을 읽고 안전하게 복구할 수 있어야 한다.

그림의 상자는 논리적 책임을 뜻한다. 첫 구현은 기존 Rust 프로세스 안에서 가능하다. Core의 정책과 상태 전이, storage의 내구성, providers의 모델 통신, tools의 실제 동작, Hub의 장치 연결을 구분한다. 별도 서버, 그래프 DB, 멀티에이전트 조직은 선행 조건이 아니다. AGY와 Codex 위임 세션은 각 엔진의 내부 루프를 사용하므로 본 설계의 보장 범위는 네이티브 실행으로 한정한다.

## 2. 제어 루프와 한 번의 실행 계획

```mermaid
flowchart TD
  I["목표 접수 또는 run_id 복원"] --> B{"취소 · 시간 · 토큰 · 비용 · 권한"}
  B -->|중단| Z["미완료 사유와 마지막 증거 보존"]
  B -->|계속| O["현재 상태 관측 · 필요한 문맥 선택"]
  O --> M["모델이 다음 행동 또는 답변 제안"]
  M -->|행동| P{"계획과 인자 검증"}
  P -->|수정 필요| B
  P -->|유효| D["한 버전의 DAG 실행"]
  D -->|노드별 관측값| V{"인수 조건과 외부 변경 판정"}
  M -->|답변 후보| V
  V -->|필수 검증 통과| F["검증 완료 · 근거와 산출물 반환"]
  V -->|일시 오류 · 재시도 안전| T["제한된 대기 · 시도 예산 차감"]
  T --> B
  V -->|검사 실패 · 새 근거 있음| R["실패 원인 · 수정 대상 · 무효화할 노드"]
  R --> B
  V -->|변경 결과 불명| Q["외부 상태 대조 · 필요시 사용자 확인"]
  Q -->|증거 확보| B
  Q -->|확인 불가| Z
  V -->|무진전 · 거부 · 검증 불가| Z
```

**반복은 상위 제어 루프에 둔다. 한 버전의 작업 그래프는 비순환으로 유지한다.** 예를 들어 테스트가 실패하면 기존 그래프에 역방향 간선을 추가하지 않는다. 실패한 테스트, 바뀐 입력과 유효한 산출물을 기록하고 필요한 부분만 새 버전으로 계획한다. 기존 계획을 그대로 이어가는 재개와 입력이 달라진 재계획을 구별한다.

| 결정 | 결정하는 쪽 | 최소 근거 |
|---|---|---|
| 무엇을 달성할지 | 사용자와 호출 애플리케이션 | 범위, 금지 사항, 필수 검사, 중단 조건 |
| 어떤 수단을 쓸지 | 모델이 제안하고 Core가 검증 | 노드별 입력, 선행 조건, 읽고 바꿀 대상 |
| 지금 실행해도 되는지 | Core의 정책 검사 | 현재 권한, 승인 대상과 실제 인자의 일치, 남은 자원 |
| 작업이 끝났는지 | 검증기와 실행 제어기 | 요청 버전과 일치하는 결과, 필수 검사, 미확정 변경 유무 |
| 실패 후 무엇을 할지 | Core가 허용된 경로를 결정하고 모델이 수정안 제시 | 오류 종류, 실행 여부, 새 증거, 잔여 예산 |

일반 질의는 도구나 그래프 없이 답할 수 있다. 상태를 바꾸는 요청은 답변 작성과 검증 성공을 구별한다. 외부 검사가 없으면 확인한 범위만 보고한다. 모델이 인수 조건을 완화하거나 자신의 답변으로 검증 결과를 대체할 수 없게 한다.

## 3. 실행 그래프 예시 · ESP32 펌웨어 변경

```mermaid
flowchart TB
  S["소스와 변경 범위 읽기"] --> E["허용된 파일 수정"]
  B["보드 · SDK 설정 읽기"] --> C["대상 보드 빌드"]
  E --> C
  E --> U["호스트 단위 테스트"]
  C --> A["펌웨어 산출물<br/>대상 · 해시 · 빌드 버전"]
  A --> J{"배포 전 필수 검사 통과"}
  U --> J
  J -->|빌드 요청만| F["빌드 결과 보고"]
  J -->|실장비 요청 포함| P["장치 ID · 이미지 해시 승인"]
  P --> L["Hub 장치 독점 예약"]
  L --> W["플래시 의도 기록 후 실행"]
  W --> V["부팅 · 버전 · 기능 확인"]
  V --> R["점유 해제 · 검증 결과 보고"]
```

이 그림은 **목표 설계 예시**다. 물리 장비를 실행하지 않았다. 보드 설정이 느려도 소스 확인이 끝나면 허용된 편집을 진행할 수 있다. 빌드와 호스트 테스트의 출력 디렉터리가 겹치면 직렬화한다. 빌드 성공만으로 플래시 권한이 생기지 않는다. 실패·취소 시에도 점유를 정리하고 장치 상태가 불분명하면 재할당을 보류한다.

**간선에는 서로 다른 의미가 있다.** 순서 의존은 선행 성공을 요구한다. 데이터 의존은 검증한 산출물 참조와 버전을 전달한다. 자원 충돌은 스케줄러에서 관리한다. 한 파일에 대한 두 쓰기나 같은 보드에 대한 플래시는 동시에 실행하지 않는다. 완료 후 항상 실행할 정리 작업에는 별도의 종료 조건을 둔다.

| 구성 | 첫 버전에서 고정할 계약 | 후속 확장 |
|---|---|---|
| 노드 | 안정적인 ID, 도구와 스키마 버전, 입력, 선행 노드, 위험 등급, 시간 한도 | 예상 소요 시간, 우선순위 |
| 데이터 전달 | 허용한 출력 필드와 타입, 크기 제한, 산출물 해시, 누락 시 중지 | 큰 산출물 보관소와 수명 정책 |
| 합류 | 필수 선행 조건 모두 충족, 실패 전파, 독립 가지 계속, 정리 경로 | 선택 분기, 일부 성공 허용, 동적 분할 |
| 준비 큐 | 완료 이벤트마다 직접 후속 노드를 해제하고 자원 한도를 적용 | 임계 경로 기반 우선 배정과 공정성 |
| 병합 | 서로 다른 키는 독립 반영, 같은 키는 명시한 병합 규칙 또는 충돌 | 격리된 작업공간의 패치 병합 및 재검증 |
| 재사용 | 같은 입력·환경·도구 버전과 검증된 산출물에 한정 | 변경된 입력의 후손만 무효화하는 증분 실행 |

데이터 흐름에는 문자열 명령 치환을 허용하지 않는다. 예를 들어 빌드 노드의 출력을 셸 명령에 삽입하지 않고, 검증된 `artifact_id`를 장치 도구의 타입이 정해진 입력으로 전달한다.

## 4. 실행 원장과 장애 복구

```mermaid
sequenceDiagram
  participant A as Core
  participant J as 실행 원장
  participant T as 도구 또는 장치
  participant R as Reef
  A->>J: 실행 소유권과 버전 확인, 변경 의도 저장
  J-->>A: 저장 확정
  A->>T: 승인된 입력과 안정적인 작업 ID 전달
  Note over A,T: 실제 변경 직후 응답이 유실될 수 있음
  A->>J: 재시작 후 미확정 작업 조회
  A->>T: 같은 ID의 처리 결과 또는 사후 상태 조회
  alt 완료를 입증
    T-->>A: 증표 또는 검증된 사후 상태
    A->>J: 결과 확정, 완료 노드 제외
  else 미실행을 입증하고 이전 실행을 차단
    A->>A: 정책과 기한 재검사
    A->>T: 동일 작업 ID로 새 시도
  else 어느 쪽도 입증 불가
    A->>J: 결과 불명으로 보류, 자동 재실행 금지
  end
  J-->>R: 원문을 제외한 이벤트 비동기 전달
```

**어떤 상태를 어디에 저장하나**

| 저장 대상 | 책임과 수명 | 요약·재시작 뒤 필요한 내용 |
|---|---|---|
| 대화와 모델 문맥 | 요약하거나 다시 구성할 수 있는 표현 | 요청 요지, 최근 관측, 실행 ID 참조 |
| 실행 원장 | Core가 신뢰하는 작업 상태. 저장 구현은 storage에 둔다 | 목표·인수 조건 버전, DAG, 노드 상태, 시도, 승인 범위, 예산, 증거 참조 |
| 산출물과 외부 시스템 | 실제 변경의 증명과 원본 데이터 | 입력 및 결과 해시, 장치 식별자, 처리 영수증, 상태 조회 수단 |
| Reef | 비동기 진단과 통계 | 지연, 비용, 실패 분류, 재개 결과. 실행 권한과 복구 판단은 Core에 둔다 |

**식별자 예시**. `run_id`는 여러 대화 턴과 재시작을 걸친 한 목표를 가리킨다. `plan_rev`는 계획 수정 때 증가한다. `node_id`는 계획 안의 작업을 가리킨다. `operation_id`는 사용자가 의도한 하나의 외부 변경으로, 재전송해도 유지한다. `attempt_id`는 실제 시도마다 새로 만든다. 공급자의 `tool_call_id`는 응답 연결에 쓴다. 같은 인자라도 사용자가 의도한 두 번의 작업은 구별한다.

**저장 규칙**. 외부 변경 전 의도를 저장하지 못하면 실행하지 않는다. 같은 체크포인트를 두 클라이언트가 재개할 때는 예상 버전에 대한 조건부 갱신으로 하나만 소유권을 얻는다. 장시간 원격 작업은 기한과 소유권 세대를 사용한다. 기한 만료만으로 이전 작업의 미실행이 증명되지 않는다. 이전 소유자의 지연된 쓰기를 대상에서도 차단할 수 없으면 결과 확인 전 재배정하지 않는다.

**보장의 한계**. 원장에 작업 ID를 기록하는 것만으로 임의 셸 명령의 중복 효과를 막을 수 없다. 외부 서비스가 같은 ID와 요청 내용을 원자적으로 확인하거나, 검증 가능한 사후 상태를 제공해야 한다. 변경과 증표를 따로 쓰는 프로그램에는 둘 사이의 장애 구간이 남는다. 증표 부재는 미실행의 근거가 아니다. 보상은 별도 권한과 실패 처리가 필요한 새 작업이다.

## 5. 현재 구현과의 차이

표의 ‘확인’은 코드 또는 해당 시험에서 확인한 범위다. 제안 기능은 구현됐다고 간주하지 않았다. 아래 근거는 2026-12-20 작업 트리 기준이다.

| 영역 | 확인한 구현 | 설계상 빠진 부분과 영향 |
|---|---|---|
| 목표와 종료 | [Core의 턴 처리](../crates/core/src/agent/mod.rs#L419)와 [검증](../crates/core/src/agent/verify.rs#L10)은 지정 검사를 최대 3회 수행한다. 실패 후 변경 작업과 작업공간 지문 변화도 확인한다. | 검증 옵션이 없으면 도구 없이 답변하는 것으로 턴이 끝난다. 스텝 소진 후 답변 합성도 가능하다. 실행 성공, 목표 달성, 검증 불가를 분리해야 한다. |
| 무진전 감지 | [Progress](../crates/core/src/agent/progress.rs#L55)가 도구와 인자별 실패 및 최대 8스텝 길이의 동일한 읽기 반복을 감지한다. | 카운터는 턴마다 초기화된다. 시간만 달라지는 출력이나 경로 표기 차이에 취약하다. 목표별 미해결 검사와 오류 종류를 추적하고 의미 있는 진전의 근거를 남긴다. |
| 예산 | [모델 호출](../crates/core/src/agent/mod.rs#L323), [전송 재시도](../crates/providers/src/transport/retry.rs#L6), [하위 에이전트](../crates/core/src/agent/subagent.rs#L184), [셸](../crates/tools/src/system/shell.rs#L84)에 각각 제한이 있다. | 상위 실행의 마감과 토큰·비용·동시성 한도를 하위 실행에 배분하고 반납하는 계약이 필요하다. 재시도 중첩과 마지막 검증 비용까지 포함한다. |
| 그래프 | [계획 검증](../crates/core/src/agent/graph.rs#L172)은 최대 16개 노드와 순환·누락·중복 등을 검사한다. [읽기 실행](../crates/core/src/agent/executor.rs#L52)은 연속된 읽기 구간 안에서 선행 완료 즉시 후속 작업을 연다. | 도구 인자는 미리 정해진다. 모든 쓰기와 승인 요청은 장벽이다. 타입이 있는 출력 전달, 부분 실패 합류 규칙, 장치별 한도와 입력 변경 무효화가 필요하다. |
| 실행 기록 | [변경 전 의도 저장](../crates/core/src/agent/session.rs#L128), [파일 단위 교체](../crates/storage/src/db.rs#L32), [잔여 그래프 계산](../crates/core/src/agent/graph.rs#L88)이 있다. | 공급자 요청 ID로 대화에서 계획을 찾는다. 대화 요약 이후 복구가 깨지는 사례를 재현했다. 같은 세션에 대한 동시 재개를 하나로 제한하는 조건부 저장도 필요하다. |
| 승인 | [도구 실행 정책](../crates/core/src/agent/executor.rs#L196)이 PLAN과 명시적 거부를 적용한다. [MCP 어댑터](../crates/mcp/src/mcp/adapter.rs#L100)는 외부 도구를 Execute로 분류한다. | [ACP 세션](../apps/cli/src/modes/acp_server/mod.rs#L392)은 자동 승인으로 시작한다. [부트스트랩](../apps/cli/src/runtime/bootstrap.rs#L107)과 [자동 승인 처리기](../crates/core/src/ports/tool.rs#L209)를 보면 Ask가 실제 사용자 승인으로 이어진다고 보장할 수 없다. CLI의 권한 15건과 별개로 시험한다. |
| 복구 | [사후 상태 확인](../crates/core/src/agent/session.rs#L174)은 파일과 협력 명령의 증표를 대조한다. [Hub](../apps/hub/src/domain/pool.rs#L281)는 명령 기한과 재연결을 관리한다. | 일반 명령은 결과 유실 시 판단 근거가 부족하다. 작업별로 읽기, 상태 조회 가능, 수신처 중복 제거 가능, 확인 불가를 구분한다. |
| 관측 | [Reef 어댑터](../crates/storage/src/reef.rs#L103)는 모델·도구·검사·복구·턴 지표를 기록한다. | 현재 의존성 차단과 정책 거부가 모두 rejected로 집계될 수 있다. 턴의 ok는 함수가 정상 반환했다는 뜻이다. 목표 달성률과 분리하고 수신기의 허용 목록도 함께 버전 관리한다. |

### 실제로 재현한 문제 · 요약하면 재개 지점이 사라진다

같은 릴리스 CLI를 PLAN 모드와 로컬 모의 모델로 실행했다. 첫 턴에서 `gate` 읽기를 실패시켜 그 결과에 의존하는 `tail`을 차단했다. 두 턴의 답변 길이만 바꾸고, 네 번째 턴 직전에 누락한 파일을 만든 뒤 동일한 `resume_from`을 요청했다. 요약문 자체에도 체크포인트 이름 `cp`를 보존했다.

| 조건 · 각 3회 | 자동 요약 | 저장된 cp 개수의 턴별 변화 | 마지막 턴에 gate와 tail 완료 | CLI 종료 0 |
|---|---:|---|---:|---:|
| 중간 답변 각각 16바이트 | 0회씩 | 1 → 1 → 1 → 1 | 3/3 | 3/3 |
| 중간 답변 각각 250,000바이트 | 1회씩 | 1 → 1 → 1 → 0 | 0/3 | 3/3 |

아래는 당시 구현에 대한 설명이다. 현재 구현은 [README](../README.md)의 Compaction 항목을 따른다. [요약 코드](../crates/core/src/agent/compact.rs)는 최근 두 사용자 턴을 유지하고 오래된 메시지를 요약한다. 미확정 변경 정보 일부는 옮기지만 완료되지 않은 그래프 정의는 별도로 옮기지 않는다. [재개 코드](../crates/core/src/agent/graph.rs#L88)는 기존 메시지의 구조화된 요청을 검색하므로 ID가 요약문에 있어도 찾지 못한다. 이 사례는 긴 문맥에서 모델이 기억할 확률을 재는 시험이 아니다. 같은 결정을 내린 모의 모델로 저장과 복원 경로를 격리한 실험이다.

**첫 설계 검증 조건**은 전후 두 조건에서 동일한 잔여 노드가 실행되는 것이다. 보조 대책으로 미완료 그래프가 포함된 그룹을 요약 대상에서 잠시 제외할 수 있다. 장기 실행에서는 실행 원장과 대화 수명을 분리하고, 요약 후에는 목표·잔여 계획·미확정 작업을 원장에서 다시 구성한다.

### 복구율 50%의 해석

[기존 시험 결과 재집계와 새 대조 실험](../eval/harness-baseline-2026-12-20.json) · 릴리스 SHA-256 앞 12자리 `72ff05de01bb`. 이전 셸 시험과 증표 시험의 기록을 같은 바이너리 기준으로 재집계했다. 이번 조사에서 새로 실행한 것은 요약 대조 실험이다.

| 기존 일반 셸 시나리오 | 건수 | 모든 장애 주입 | 최종 상태와 적용 횟수 일치 | 자동 완료 및 전체 통과 |
|---|---:|---:|---:|---:|
| 변경 전 단절, 확인 응답 유실, 중복·지연 전달 | 50 | 50 | 50 | 50 |
| 첫 번째 또는 두 번째 변경 직후 중단 | 20 | 20 | 0 | 0 |
| 같은 변경 재중단 또는 재시작 뒤 응답 유실 | 20 | 0 | 0 | 0 |
| 앞선 단절 후 마지막 변경 직후 중단 | 10 | 10 | 10 | 0 |
| 합계 | **100** | **80** | **60** | **50** |

- 100건에서 관측된 중복 적용과 시간 초과는 각각 0건이다. 최종 상태가 맞는 60건 가운데 10건은 완료 확인이 빠졌다. 후속 장애까지 주입하지 못한 20건은 기존 채점 규칙대로 실패에 포함한다.
- [일반 셸 평가기](../scripts/measure-native-recovery.py#L92)는 모의 모델이 `run_command`를 발행하고 반환 문자열의 `EFFECT_OK`를 읽어 다음 작업을 정한다. [채점기](../eval/hard-v1/recovery.py#L132)는 장애 주입, 자동 완료, 실제 효과를 함께 요구한다. 이 시험은 DAG 처리량이나 계획 품질을 측정하지 않는다.
- [증표 기반 DAG 시험](../scripts/measure-commit-recovery.py#L23)은 3건이 판정 기준을 충족했다. 정상 증표 1건은 후속 작업을 완료했고 증표 누락·불일치 2건은 안전하게 보류했다. 3건 모두 자동 완료한 것으로 집계하면 안 된다. 별도 검증 루프는 11/11, CLI 권한은 15/15였다.
- **평가기 자체의 한계**도 있다. 같은 단계의 변경 직후 두 번 중단하는 일정에서 [기존 도우미](../scripts/measure-native-recovery.py#L32)는 실제 변경을 적용한 뒤에만 해당 장애 신호를 낸다. 완료된 변경을 건너뛰면 두 번째 신호가 발생하지 않는다. 도우미를 그대로 재실행하면 중복 적용이나 충돌을 일으킬 수 있다. 기존 결과와 [95/100 목표](../eval/hard-v1/README.md)는 유지한다. 후속 시험 버전에는 효과 적용과 분리된 ‘결과 재조회 직후 장애’를 추가해 재조정 경로를 검증한다.

### 재현 방법

저장소 루트에서 같은 빌드의 CLI와 Python 3을 사용한다. 첫 명령은 읽기 전용 대조 실험이다. 뒤의 두 명령은 POSIX 임시 작업공간에서 스크립트가 시작한 프로세스를 강제 종료하는 기존 평가다. 결과 파일 경로는 매번 새로 만든다.

```sh
python3 -B eval/probe-graph-compaction.py target/release/manta
out=$(mktemp -d)
XDG_DATA_HOME="$out/data" python3 -B scripts/measure-commit-recovery.py target/release/manta --graph --out "$out/graph.json"
XDG_DATA_HOME="$out/data" python3 -B scripts/measure-native-recovery.py target/release/manta --out "$out/faults.jsonl"
```

## 6. 구현 전 합의할 최소 동작

다음 수치는 설계 검토를 위한 제안이다. 기존 측정값과 분리한다.

| 우선순위 | 결정 또는 불변 조건 | 통과 시험 |
|---|---|---|
| P0 | `turn_finished`, `verified`, `incomplete`, `unknown_effect` 구분 | 검사 실패, 요약 손실, 기한 소진, 결과 불명을 검증 성공으로 잘못 표시한 건수 0 |
| P0 | 미완료 실행 기록과 모델 문맥 분리 | 요약 유무, 프로세스 재시작, 정상·누락 증표를 조합한 시험에서 원장 손실 0, 확인 불가 작업 재실행 0 |
| P0 | 실제 승인과 실행 대상을 결합 | CLI·ACP·Hub 각각 거부, 승인 도중 취소, 인자·파일·장치 변경 후 과거 승인 재사용 0 |
| P0 | 같은 체크포인트의 동시 재개 방지 | 두 클라이언트가 동시에 100회 경쟁할 때 매회 단일 소유자, 중복 변경 0 |
| P1 | 계획과 산출물에 버전 부여 | 소스·SDK·보드 중 하나만 바꿨을 때 영향받는 후손만 재검증. 만료된 산출물 사용 0 |
| P1 | 공통 예산과 오류별 대응 | 재시도·하위 에이전트·검증 비용 합산, 기한 후 신규 변경 0, 취소 후 잔존 작업 관측 |
| P1 | 정체 판정의 정확도 | 정상 장시간 대기, 동일 오류, 출력 시각만 바뀌는 반복, 정상적인 여러 번의 수정에 대해 오탐률과 미탐률을 따로 측정 |
| P1 | 구조적 관측과 비용 측정 | 실행·계획·노드·시도 간 연결 누락률, 대기와 실행 시간, 실패 포함 성공당 비용을 각각 보고 |
| P2 | 안전한 병렬화 | 동일 입력·모델·동시성에서 직렬 대비 p50/p95 완료 시간, 임계 경로 길이, 오답과 중복 효과를 함께 비교 |

**실패 처리 규칙**. 읽기 일시 오류와 모델 전송 과부하는 담당 계층 한 곳에서 기한 안에 대기 후 다시 시도한다. 잘못된 인자와 결정적 컴파일 실패는 진단 또는 수정으로 돌린다. 권한 거부는 중단하거나 새 승인을 기다린다. 실제 변경 여부가 불명확한 타임아웃은 대조 절차로 보내고 동일 명령 재시도를 금지한다. 모든 경로에서 사용자가 취소할 수 있어야 한다.

**Reef 평가 루프**. 실행 시작, 계획 승인, 도구 시작·종료, 의존성 차단, 검증, 예산 종료, 재개·대조 결과를 서로 구별한다. 원문·명령·파일 내용·자격 증명은 기본 제외다. 먼저 수신기와 발신기에 호환되는 이벤트 버전을 정의한다. 실패 사례를 사람이 분류하고 익명화한 뒤 고정 회귀 세트에 넣는다. 동일 과제와 모델에서 후보를 비교하고 승인된 버전만 배포한다. 온라인 실행 중에 관측 결과로 권한이나 인수 조건을 자동 완화하지 않는다.

## 7. 조사 근거와 설계 선택

아래는 논문, 저자 및 개발팀의 공식 문서, 공개 구현을 대조한 결과다. 논문의 실험 성적이나 특정 제품의 기본 설정은 Manta의 성능 수치 또는 의무 규칙으로 옮기지 않았다. 링크는 2026-12-20 조사 기준이며 공개 저장소의 main 브랜치는 변경될 수 있다.

### 모델과 하네스의 역할

| 검토한 1차 자료 | Manta 설계에 반영할 판단 |
|---|---|
| [ReAct](https://arxiv.org/abs/2210.03629) · [OpenAI의 에이전트 루프 설명](https://openai.com/index/unrolling-the-codex-agent-loop/) | 환경 관측과 행동을 반복한다. 도구의 실제 결과를 다음 판단 입력으로 보낸다. 한 턴과 하나의 사용자 목표가 항상 일치하지 않는다. |
| [Anthropic의 에이전트 구성 패턴](https://www.anthropic.com/research/building-effective-agents) · [Google ADK의 반복 제어](https://adk.dev/agents/workflow-agents/loop-agents/) | 순서가 정해진 검사는 코드가 제어한다. 불확실한 계획 선택에 모델을 사용하고 성공 조건과 반복 상한을 함께 둔다. |
| [Reflexion](https://arxiv.org/abs/2303.11366) · [외부 피드백 없는 자기 수정의 한계](https://arxiv.org/abs/2310.01798) | 이전 오류와 시도한 대안을 짧게 보존한다. 자체 재평가만으로는 정확성을 보증할 수 없으므로 테스트와 독립 관측을 별도로 둔다. |
| [SWE-agent](https://arxiv.org/abs/2405.15793) · [OpenAI의 하네스 엔지니어링](https://openai.com/index/harness-engineering/) | 도구 인터페이스와 저장소 구조가 에이전트의 작업 능력에 영향을 준다. 변경 위치, 실패 원인, 재현 명령을 제한된 분량으로 돌려준다. |
| [장기 실행 하네스](https://www.anthropic.com/research/effective-harnesses-for-long-running-agents) · [문맥 관리](https://www.anthropic.com/research/effective-context-engineering-for-ai-agents) | 다음 세션이 목표와 남은 검사를 다시 읽게 한다. 요약의 이점과 정보 손실을 분리해 검증한다. |
| [OpenHands의 정체 탐지 구현](https://github.com/OpenHands/software-agent-sdk/blob/main/openhands-sdk/openhands/sdk/conversation/stuck_detector.py) | 반복 행동·동일 관측, 반복 오류, 교대 패턴과 반복 메시지에 서로 다른 시험을 둔다. 단순 횟수 상한은 최후의 중단 장치로 쓴다. |

### 그래프와 재개

| 검토한 1차 자료 | Manta 설계에 반영할 판단 |
|---|---|
| [LLMCompiler](https://arxiv.org/abs/2312.04511) · [Python graphlib](https://docs.python.org/3.12/library/graphlib.html) | 계획 생성, 준비 작업 선택, 실행을 분리한다. 독립된 느린 노드가 직접 의존하지 않는 후속 작업을 지연시키지 않게 한다. |
| [LangGraph 상태와 병합](https://docs.langchain.com/oss/python/langgraph/graph-api) · [체크포인트](https://docs.langchain.com/oss/python/langgraph/persistence) · [실행기 구현](https://github.com/langchain-ai/langgraph/blob/main/libs/langgraph/langgraph/pregel/_runner.py) | 상태 키마다 병합 규칙을 정한다. 대화 기억과 실행 체크포인트의 보관 수명을 구분한다. 병렬 실행의 완료와 저장 시점을 따로 시험한다. |
| [Argo의 의존 조건](https://argo-workflows.readthedocs.io/en/release-3.7/enhanced-depends-logic/) · [출력 전달](https://argo-workflows.readthedocs.io/en/latest/walk-through/output-parameters/) · [자원 동기화](https://argo-workflows.readthedocs.io/en/latest/synchronization/) | 실패, 조건 미충족, 미실행을 구분한다. 산출물이 없는 상태를 명시적으로 처리하고 장치별 잠금과 동시성 한도를 둔다. |
| [Bazel 원격 캐시](https://bazel.build/remote/caching) | 빌드 입력·명령·환경을 명시한다. 이전 산출물의 적용 가능성을 검사한다. 외부 변경에 동일한 캐싱 규칙을 적용하지 않는다. |
| [Temporal 실행 이력](https://docs.temporal.io/encyclopedia/event-history) · [워크플로 버전 관리](https://docs.temporal.io/develop/typescript/workflows/versioning) | 저장된 결정을 재생할 때 LLM을 다시 호출해 과거 계획을 추정하지 않는다. 스키마나 도구 버전이 바뀌면 호환성 확인 후 재개한다. |
| [Temporal 활동의 멱등성](https://docs.temporal.io/activity-definition) · [AWS의 안전한 재시도](https://aws.amazon.com/builders-library/making-retries-safe-with-idempotent-APIs/) | 안정적인 작업 ID와 실제 수신처의 중복 방지가 함께 필요하다. 같은 ID에 다른 입력이 오면 충돌로 판정한다. |
| [Temporal의 장애 감지](https://docs.temporal.io/encyclopedia/detecting-activity-failures) · [재시도 정책](https://docs.temporal.io/encyclopedia/retry-policies) · [AWS의 지연 및 분산 재시도](https://aws.amazon.com/builders-library/timeouts-retries-and-backoff-with-jitter/) | 큐 대기, 한 시도, 전체 수명과 하트비트 제한을 구별한다. 재시도 가능한 오류에만 상한과 무작위 지연을 적용한다. |
| [etcd 조건부 트랜잭션](https://etcd.io/docs/v3.6/learning/api/) · [AWS 트랜잭션 아웃박스](https://docs.aws.amazon.com/prescriptive-guidance/latest/cloud-design-patterns/transactional-outbox.html) | 동시 재개는 버전 비교 후 단일 갱신으로 처리한다. 상태 변경과 이벤트 발행 사이의 손실을 줄이고 중복 소비를 방지한다. 제품 선택과는 독립된 설계 원칙이다. |

### 권한, 관측과 평가

| 검토한 1차 자료 | Manta 설계에 반영할 판단 |
|---|---|
| [ACP 도구 호출과 권한 요청](https://agentclientprotocol.com/protocol/v1/tool-calls) · [OpenAI Agents SDK 승인과 재개](https://openai.github.io/openai-agents-python/human_in_the_loop/) · [LangGraph 중단과 재개](https://docs.langchain.com/oss/python/langgraph/interrupts) | 승인 대기를 저장할 수 있는 상태로 만든다. 실제 인자와 대상의 버전을 다시 비교한다. 승인 전에 실행한 변경이 재개 때 반복되지 않게 한다. |
| [MCP 도구 규격](https://modelcontextprotocol.io/specification/2025-11-25/server/tools) · [AgentDojo](https://arxiv.org/abs/2406.13352) | 외부 도구 설명과 결과를 신뢰 경계 밖의 데이터로 취급한다. 모델이 읽은 텍스트로 권한이 늘어나지 않도록 한다. |
| [OpenTelemetry의 도구 실행 의미 규약](https://github.com/open-telemetry/semantic-conventions-genai/blob/main/docs/gen-ai/execute-tool.md) | 도구 호출을 개별 실행으로 연결한다. 인자와 결과 본문은 선택적 수집으로 다루고 기본 지표에서 제외한다. |
| [τ-bench](https://arxiv.org/abs/2406.12045) · [Anthropic의 에이전트 평가 방법](https://www.anthropic.com/research/demystifying-evals-for-ai-agents) · [SWE-bench 평가기](https://www.swebench.com/SWE-bench/guides/evaluation/) | 최종 환경과 검증 결과를 채점한다. k회 중 한 번 성공하는 pass@k와 k회 모두 성공하는 pass^k를 병기한다. 인프라 오류와 과제 실패를 따로 기록한다. |
