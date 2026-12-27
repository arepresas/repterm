# Changelog

All notable changes to this project are documented here.

## [0.12.0](https://github.com/arepresas/repterm/compare/v0.11.0...v0.12.0) (2026-12-27)


### Features

* **ci:** drop macOS and Windows support and ship Linux .deb only ([#251](https://github.com/arepresas/repterm/issues/251)) ([#253](https://github.com/arepresas/repterm/issues/253)) ([ce141b2](https://github.com/arepresas/repterm/commit/ce141b20ed703e6f7bbc6cd6d582f4b0134132f4))
* **tabs:** keep long terminal output visible instead of auto collapsing it ([#247](https://github.com/arepresas/repterm/issues/247)) ([#250](https://github.com/arepresas/repterm/issues/250)) ([8f21b26](https://github.com/arepresas/repterm/commit/8f21b26353986b9405e864e9e61c5c4d2a7e44dd))
* **tabs:** keep the command block toolbar from covering terminal output ([#248](https://github.com/arepresas/repterm/issues/248)) ([#249](https://github.com/arepresas/repterm/issues/249)) ([e280c26](https://github.com/arepresas/repterm/commit/e280c2680923b4749fc526810f8fcb8f79100e64))

## [0.11.0](https://github.com/arepresas/repterm/compare/v0.10.0...v0.11.0) (2026-12-21)


### Features

* **tabs:** place the command block hover toolbar next to the hovered block instead of pinned ([#235](https://github.com/arepresas/repterm/issues/235)) ([#237](https://github.com/arepresas/repterm/issues/237)) ([f76a6f5](https://github.com/arepresas/repterm/commit/f76a6f5fb0a1edd04c59d03791a7d5d1634dcee4))
* **tabs:** show home instead of a bare for tabs whose cwd is home ([#238](https://github.com/arepresas/repterm/issues/238)) ([#239](https://github.com/arepresas/repterm/issues/239)) ([600bc7c](https://github.com/arepresas/repterm/commit/600bc7ce3afc86305d95b10d0fdf1670abc2b485))


### Bug Fixes

* **app:** copying from nano alternate screen no mouse mode in a herdr launched repterm does ([#236](https://github.com/arepresas/repterm/issues/236)) ([#242](https://github.com/arepresas/repterm/issues/242)) ([4403832](https://github.com/arepresas/repterm/commit/440383281fb4cac53e88e9a4e08f809e9f5e0010))
* **tabs:** tab accepts the ghost suggestion instead of passing shell completion through right ([#234](https://github.com/arepresas/repterm/issues/234)) ([#241](https://github.com/arepresas/repterm/issues/241)) ([ac015c4](https://github.com/arepresas/repterm/commit/ac015c49248275d7574158d807df08865a2b8f24))

## [0.10.0](https://github.com/arepresas/repterm/compare/v0.9.0...v0.10.0) (2026-12-21)


### Features

* **app:** give each tab its own independent agent conversation ([#226](https://github.com/arepresas/repterm/issues/226)) ([#227](https://github.com/arepresas/repterm/issues/227)) ([cd9144c](https://github.com/arepresas/repterm/commit/cd9144ca654a3bb23b23af6e3a1e54badad8f03b))
* **app:** low add asciicast terminal session recording ([#174](https://github.com/arepresas/repterm/issues/174)) ([#212](https://github.com/arepresas/repterm/issues/212)) ([d18bc3e](https://github.com/arepresas/repterm/commit/d18bc3ec0072fdfa661eb74b6b1983a7a33980ae))
* **ci:** low define and implement platform support policy ([#163](https://github.com/arepresas/repterm/issues/163)) ([#214](https://github.com/arepresas/repterm/issues/214)) ([e7babf3](https://github.com/arepresas/repterm/commit/e7babf3cfdb85e34ff1a2e047651df9715e0d43d))
* **llm:** make chat and terminal modes independent agent commands must not pollute or wedge ([#220](https://github.com/arepresas/repterm/issues/220)) ([#223](https://github.com/arepresas/repterm/issues/223)) ([9776c87](https://github.com/arepresas/repterm/commit/9776c879bd3c8808b4a42e33030e2a0f0ef12d76))
* **llm:** navigate sent chat messages with up down in the composer ([#219](https://github.com/arepresas/repterm/issues/219)) ([#228](https://github.com/arepresas/repterm/issues/228)) ([37f095e](https://github.com/arepresas/repterm/commit/37f095e6ded5e79c11eebce3ff46677bd1a3096a))
* **llm:** show agent progress while the model is thinking ([#218](https://github.com/arepresas/repterm/issues/218)) ([#224](https://github.com/arepresas/repterm/issues/224)) ([38e2ac0](https://github.com/arepresas/repterm/commit/38e2ac07911af9e559e547c4572865c3aebec115))
* **tabs:** add opt in live session attachment and restore ([#173](https://github.com/arepresas/repterm/issues/173)) ([#229](https://github.com/arepresas/repterm/issues/229)) ([408adb9](https://github.com/arepresas/repterm/commit/408adb9f18c3cf516c58174755426d0bd7ba9b08))
* **tabs:** keep terminal history clean no agent exec scaffolding in scrollback no colored ([#221](https://github.com/arepresas/repterm/issues/221)) ([#222](https://github.com/arepresas/repterm/issues/222)) ([ec44c96](https://github.com/arepresas/repterm/commit/ec44c9686dbfca97f846e9ad968fa526fa0ba95f))
* **tabs:** low add opt in kitty or sixel image support ([#175](https://github.com/arepresas/repterm/issues/175)) ([#211](https://github.com/arepresas/repterm/issues/211)) ([baf50d6](https://github.com/arepresas/repterm/commit/baf50d6088005550a9a2fab24a3fa8809d5fe1bf))
* **tabs:** low add session schema validation and migrations ([#161](https://github.com/arepresas/repterm/issues/161)) ([#215](https://github.com/arepresas/repterm/issues/215)) ([e3636f0](https://github.com/arepresas/repterm/commit/e3636f05e0aca45f85333199f810d10d3c796789))


### Bug Fixes

* **app:** guard live sessions by workspace ownership ([#231](https://github.com/arepresas/repterm/issues/231)) ([860a951](https://github.com/arepresas/repterm/commit/860a951b195e9140e94a0ced29adb775419cca78))
* **ci:** park agent-todo issues as stuck after repeated failures ([#213](https://github.com/arepresas/repterm/issues/213)) ([e2c66f4](https://github.com/arepresas/repterm/commit/e2c66f46b86c9f930be8daed43c248d153ef04ba))
* **docs:** avoid grep early-exit races in the docs check ([#233](https://github.com/arepresas/repterm/issues/233)) ([185a7c3](https://github.com/arepresas/repterm/commit/185a7c305fc573ae05928f07d548fe11dd2d5352))
* **llm:** dialogs and chat panel do not adapt to the window size content clipped approval ([#225](https://github.com/arepresas/repterm/issues/225)) ([#230](https://github.com/arepresas/repterm/issues/230)) ([71bb348](https://github.com/arepresas/repterm/commit/71bb34856ddb9c98f7ef139c6856e1d333db4df8))
* **shell:** load prompt hooks at spawn and drop restored-bookmark dots ([#217](https://github.com/arepresas/repterm/issues/217)) ([ada7904](https://github.com/arepresas/repterm/commit/ada7904f15ce93bd6031b75a0eb79c78167e00f8))

## [0.9.0](https://github.com/arepresas/repterm/compare/v0.8.0...v0.9.0) (2026-12-18)


### Features

* **app:** add container and kubernetes workflow panel ([#168](https://github.com/arepresas/repterm/issues/168)) ([#194](https://github.com/arepresas/repterm/issues/194)) ([4bcf83f](https://github.com/arepresas/repterm/commit/4bcf83f009f59025552b37c53d17a33f9f4f3159))
* **app:** high add linux process and service management panel ([#166](https://github.com/arepresas/repterm/issues/166)) ([#181](https://github.com/arepresas/repterm/issues/181)) ([26541e0](https://github.com/arepresas/repterm/commit/26541e0dba27d99ceb835e856cef175cbc5fa6be))
* **app:** high continue splitting the app monolith into focused modules ([#149](https://github.com/arepresas/repterm/issues/149)) ([#189](https://github.com/arepresas/repterm/issues/189)) ([75fa94b](https://github.com/arepresas/repterm/commit/75fa94bdf4d41d7f089a4de8a45cb24b08b02e10))
* **app:** high translate agent tool diagnostics to english ([#148](https://github.com/arepresas/repterm/issues/148)) ([#190](https://github.com/arepresas/repterm/issues/190)) ([a0223b8](https://github.com/arepresas/repterm/commit/a0223b88779abf426659845f4b3165e69ed96676))
* **app:** medium add listening ports inspection panel ([#172](https://github.com/arepresas/repterm/issues/172)) ([#193](https://github.com/arepresas/repterm/issues/193)) ([96d3c87](https://github.com/arepresas/repterm/commit/96d3c87261c6a3c201278557d4eac2b13d00a20a))
* **app:** medium bound and manage background worker threads ([#153](https://github.com/arepresas/repterm/issues/153)) ([#207](https://github.com/arepresas/repterm/issues/207)) ([a54b4e8](https://github.com/arepresas/repterm/commit/a54b4e847da8c524e81e55e43fbf813051a3acb3))
* **app:** medium harden and evaluate the workflow yaml parser ([#158](https://github.com/arepresas/repterm/issues/158)) ([#205](https://github.com/arepresas/repterm/issues/205)) ([ccf9e0d](https://github.com/arepresas/repterm/commit/ccf9e0de09fd2c1277176b62b2f695e730f140ea))
* **app:** medium reduce idle repaint and cpu usage ([#155](https://github.com/arepresas/repterm/issues/155)) ([#198](https://github.com/arepresas/repterm/issues/198)) ([7b53144](https://github.com/arepresas/repterm/commit/7b5314458cb20fafeebf1daceba7d141a8d9b76b))
* **ci:** low consolidate command line argument parsing ([#160](https://github.com/arepresas/repterm/issues/160)) ([#196](https://github.com/arepresas/repterm/issues/196)) ([0c7d664](https://github.com/arepresas/repterm/commit/0c7d664fddc3e1fa9bc4a4d9951f950e95b9a964))
* **ci:** medium add property based tests for parsers and command policy ([#157](https://github.com/arepresas/repterm/issues/157)) ([#206](https://github.com/arepresas/repterm/issues/206)) ([f05a67a](https://github.com/arepresas/repterm/commit/f05a67ad469cac364bec2a2f8340c5eee2f4c0d5))
* **ci:** medium evaluate a gui independent repterm core crate ([#159](https://github.com/arepresas/repterm/issues/159)) ([#204](https://github.com/arepresas/repterm/issues/204)) ([18cfdcf](https://github.com/arepresas/repterm/commit/18cfdcff8454e4cf1c785bf5f06a5903514842aa))
* **ci:** medium expand coverage gate to critical domain modules ([#156](https://github.com/arepresas/repterm/issues/156)) ([#197](https://github.com/arepresas/repterm/issues/197)) ([3420209](https://github.com/arepresas/repterm/commit/342020960fdb6777bb60aaf201801cff0378bea9))
* **llm:** high add opt in kernel sandbox for agent commands ([#167](https://github.com/arepresas/repterm/issues/167)) ([#180](https://github.com/arepresas/repterm/issues/180)) ([f14402d](https://github.com/arepresas/repterm/commit/f14402d9454d3029b10ff02a08d255afa615aedf))
* **llm:** high close the filesystem approval toctou gap ([#152](https://github.com/arepresas/repterm/issues/152)) ([#186](https://github.com/arepresas/repterm/issues/186)) ([650dded](https://github.com/arepresas/repterm/commit/650dded65ef07ebcce230c8058c525d3a44e7792))
* **llm:** high make agent filesystem writes atomic ([#151](https://github.com/arepresas/repterm/issues/151)) ([#187](https://github.com/arepresas/repterm/issues/187)) ([260ecdb](https://github.com/arepresas/repterm/commit/260ecdb1fc1ae074ded43c629006b70710f8acae))
* **llm:** high move filesystem tools off the ui thread and bound reads ([#150](https://github.com/arepresas/repterm/issues/150)) ([#188](https://github.com/arepresas/repterm/issues/188)) ([53429b6](https://github.com/arepresas/repterm/commit/53429b61c56a11ba14b60a845a4a661992805963))
* **llm:** medium add pdf reading tool for the ai agent ([#179](https://github.com/arepresas/repterm/issues/179)) ([#192](https://github.com/arepresas/repterm/issues/192)) ([6640cf7](https://github.com/arepresas/repterm/commit/6640cf76044b071cf46dfa948fca156fe235227d))
* **llm:** medium reuse the llm http client and add model discovery timeout ([#154](https://github.com/arepresas/repterm/issues/154)) ([#199](https://github.com/arepresas/repterm/issues/199)) ([f4337d1](https://github.com/arepresas/repterm/commit/f4337d1dc384df32287f47f1874c708d65676baf))
* **shell:** detect and explicitly load project environments ([#169](https://github.com/arepresas/repterm/issues/169)) ([#203](https://github.com/arepresas/repterm/issues/203)) ([dd0cd0d](https://github.com/arepresas/repterm/commit/dd0cd0d9c535c614d121c858565738e0ff5c2f2f))
* **shell:** low add safe previews for risky shell commands ([#176](https://github.com/arepresas/repterm/issues/176)) ([#210](https://github.com/arepresas/repterm/issues/210)) ([d09d934](https://github.com/arepresas/repterm/commit/d09d934a2119f28fb0c9ab6b5d168290e1fc4ec4))
* **tabs:** add first class ssh connection workflows ([#165](https://github.com/arepresas/repterm/issues/165)) ([#183](https://github.com/arepresas/repterm/issues/183)) ([562941e](https://github.com/arepresas/repterm/commit/562941e8cadaf6e4ab55a68560bc215e5e8fb35b))
* **tabs:** high add structured compiler and test diagnostics ([#164](https://github.com/arepresas/repterm/issues/164)) ([#182](https://github.com/arepresas/repterm/issues/182)) ([5ecf18c](https://github.com/arepresas/repterm/commit/5ecf18c24dd087b95e25acb577412a5804375f9a))
* **tabs:** low support resizable mixed split pane trees ([#162](https://github.com/arepresas/repterm/issues/162)) ([#195](https://github.com/arepresas/repterm/issues/195)) ([7b2fb7f](https://github.com/arepresas/repterm/commit/7b2fb7fe1159a7e7b98f392c9240c81352ee3fd0))
* **tabs:** medium add log follow filters and bookmarks ([#171](https://github.com/arepresas/repterm/issues/171)) ([#201](https://github.com/arepresas/repterm/issues/201)) ([7b49aa1](https://github.com/arepresas/repterm/commit/7b49aa16ae0be571e621c587b795061742fb6e43))
* **tabs:** medium add structured test results and targeted reruns ([#170](https://github.com/arepresas/repterm/issues/170)) ([#202](https://github.com/arepresas/repterm/issues/202)) ([31a8df4](https://github.com/arepresas/repterm/commit/31a8df4fda0e583a8eeb9aafa838b20f27dc222c))


### Bug Fixes

* **app:** rustsec 2026 0441 pin utils is unmaintained ([#191](https://github.com/arepresas/repterm/issues/191)) ([#200](https://github.com/arepresas/repterm/issues/200)) ([2a7886c](https://github.com/arepresas/repterm/commit/2a7886c5e6e8b01fb4a8e0ba7937841a261b4bf9))
* park agent issues in Backlog and keep settings footer visible ([#208](https://github.com/arepresas/repterm/issues/208)) ([1bdb8d6](https://github.com/arepresas/repterm/commit/1bdb8d626e936777d11fe3d19ee7c29fecfde468))

## [0.8.0](https://github.com/arepresas/repterm/compare/v0.7.0...v0.8.0) (2026-12-14)


### Features

* **ci:** agent auto triage area duplicates needs info gate ([#79](https://github.com/arepresas/repterm/issues/79)) ([#129](https://github.com/arepresas/repterm/issues/129)) ([7eae03a](https://github.com/arepresas/repterm/commit/7eae03a5583406631697ba43e2b90ae459361935))
* **ci:** agent docs sync controls table and settings drift fixer ([#81](https://github.com/arepresas/repterm/issues/81)) ([#133](https://github.com/arepresas/repterm/issues/133)) ([8d67c23](https://github.com/arepresas/repterm/commit/8d67c23354366f23e0c46d45a622c3deb012cf28))
* **ci:** agent flaky test hunter with quarantine prs ([#80](https://github.com/arepresas/repterm/issues/80)) ([#128](https://github.com/arepresas/repterm/issues/128)) ([372d604](https://github.com/arepresas/repterm/commit/372d604e4f22449ed623900be4c754e02c5b7fbb))
* **ci:** agent release readiness semver changelog deb smoke ([#85](https://github.com/arepresas/repterm/issues/85)) ([#131](https://github.com/arepresas/repterm/issues/131)) ([afa9311](https://github.com/arepresas/repterm/commit/afa9311442abeca79903ceaf04a9e278b6d1880a))
* **ci:** agent secfix audit to tested cargo lock fix prs ([#82](https://github.com/arepresas/repterm/issues/82)) ([#132](https://github.com/arepresas/repterm/issues/132)) ([0288e65](https://github.com/arepresas/repterm/commit/0288e658ac6a8eec9b5c29ff4b388a5e1a7dad62))
* **ci:** auto retry agent todo failures with cap no infinite loop ([#112](https://github.com/arepresas/repterm/issues/112)) ([#122](https://github.com/arepresas/repterm/issues/122)) ([1eb5065](https://github.com/arepresas/repterm/commit/1eb5065b58450e7f4aaed4ec0e414c3ad6dc0820))
* **ci:** harden supply chain deny codeql sbom signed releases faster ci ([#64](https://github.com/arepresas/repterm/issues/64)) ([#135](https://github.com/arepresas/repterm/issues/135)) ([9e054ca](https://github.com/arepresas/repterm/commit/9e054caf1e65969ad791747ec566df24236a11a4))
* **ci:** integration and e2e test harness headless pty gui smoke ([#110](https://github.com/arepresas/repterm/issues/110)) ([#136](https://github.com/arepresas/repterm/issues/136)) ([0552f7d](https://github.com/arepresas/repterm/commit/0552f7d9c5e5bb209534afc26595c077d4769f02))
* **ci:** show agent review agent fix review as check runs on the pr ([#111](https://github.com/arepresas/repterm/issues/111)) ([#123](https://github.com/arepresas/repterm/issues/123)) ([5a7cc2a](https://github.com/arepresas/repterm/commit/5a7cc2a41750ce3e115108d3149acba3d2b37796))
* **llm:** agent sandbox hardening policy engine audit log prompt injection guards ([#67](https://github.com/arepresas/repterm/issues/67)) ([#137](https://github.com/arepresas/repterm/issues/137)) ([baf9129](https://github.com/arepresas/repterm/commit/baf9129cbb57cd1a6a506ead5c876f2fd25e1f82))
* **llm:** workflows library reusable yaml commands and ai params ([#74](https://github.com/arepresas/repterm/issues/74)) ([#134](https://github.com/arepresas/repterm/issues/134)) ([812a661](https://github.com/arepresas/repterm/commit/812a66124c5f68a061f7c73dcb5e2680247acd4c))
* **tabs:** command palette ctrl k fuzzy actions tabs git ai ([#68](https://github.com/arepresas/repterm/issues/68)) ([#130](https://github.com/arepresas/repterm/issues/130)) ([234697c](https://github.com/arepresas/repterm/commit/234697ce4d18680b438ecdd6d49592890e5731a5))


### Bug Fixes

* **app:** rustsec 2026 0649 deserializing rawvalue from map skips json validation ([#114](https://github.com/arepresas/repterm/issues/114)) ([#127](https://github.com/arepresas/repterm/issues/127)) ([9bb5fb2](https://github.com/arepresas/repterm/commit/9bb5fb228cae4555c215a0c4be0f1875e4acbb88))
* **app:** rustsec 2026 0650 parsing value from untrusted input can overflow stack ([#115](https://github.com/arepresas/repterm/issues/115)) ([#126](https://github.com/arepresas/repterm/issues/126)) ([67750a8](https://github.com/arepresas/repterm/commit/67750a86ec0399f6a3335382829ecdba5ceb941e))
* **ci:** make --area optional in commit-title helper ([#124](https://github.com/arepresas/repterm/issues/124)) ([7b4ad53](https://github.com/arepresas/repterm/commit/7b4ad53f22d2cf2637546b5187fa466f94c61f5f))
* **tools:** rename exec nonce to tag for CodeQL ([#147](https://github.com/arepresas/repterm/issues/147)) ([16ac1fb](https://github.com/arepresas/repterm/commit/16ac1fba47dfd4c739538d32cd69d650693bc34d))

## [0.7.0](https://github.com/arepresas/repterm/compare/v0.6.0...v0.7.0) (2026-12-08)


### Features

* **ci:** agent perf tracker size build startup regression comments ([#83](https://github.com/arepresas/repterm/issues/83)) ([#107](https://github.com/arepresas/repterm/issues/107)) ([77b0bbb](https://github.com/arepresas/repterm/commit/77b0bbbd306382eb3046acb228156924caa525be))
* **ci:** agent repro builder confirm bugs before todo ([#84](https://github.com/arepresas/repterm/issues/84)) ([#106](https://github.com/arepresas/repterm/issues/106)) ([2d6aaec](https://github.com/arepresas/repterm/commit/2d6aaec2e0e6e76ce0c8a19ff87b3e65913acda5))
* **llm:** agent execute mode with per command approval gate ([#78](https://github.com/arepresas/repterm/issues/78)) ([#108](https://github.com/arepresas/repterm/issues/108)) ([c3c8db3](https://github.com/arepresas/repterm/commit/c3c8db39cfdd7520ae36c5453ad01d873f99539e))
* **tabs:** command blocks group output copy re run explain error ([#70](https://github.com/arepresas/repterm/issues/70)) ([#117](https://github.com/arepresas/repterm/issues/117)) ([5f7b605](https://github.com/arepresas/repterm/commit/5f7b6057b90aed90f35de0c8233b70018d220077))
* **tabs:** ghost autocomplete and fuzzy history search ctrl r ([#71](https://github.com/arepresas/repterm/issues/71)) ([#116](https://github.com/arepresas/repterm/issues/116)) ([a7b9a3c](https://github.com/arepresas/repterm/commit/a7b9a3c10797c754fe7c039cab02d5675bbe1557))
* **tabs:** session restore and named workspaces ([#75](https://github.com/arepresas/repterm/issues/75)) ([#109](https://github.com/arepresas/repterm/issues/109)) ([d38d517](https://github.com/arepresas/repterm/commit/d38d517e6d33c15e477e91a5b63b608b0b77b7dc))

## [0.6.0](https://github.com/arepresas/repterm/compare/v0.5.0...v0.6.0) (2026-12-04)


### Features

* **ci:** coverage gate with llvm cov and nextest starting with tools llm gitinfo ([#63](https://github.com/arepresas/repterm/issues/63)) ([#99](https://github.com/arepresas/repterm/issues/99)) ([0439d67](https://github.com/arepresas/repterm/commit/0439d67a0817c373a61d9415507a4baa844f5ace))
* **tabs:** clickable file line and url links with ctrl click ([#72](https://github.com/arepresas/repterm/issues/72)) ([#98](https://github.com/arepresas/repterm/issues/98)) ([260553a](https://github.com/arepresas/repterm/commit/260553acdc9eb2fef9c754c3ff1118bfe021ddf9))
* **tabs:** scrollback search ctrl f with regex and minimap ([#73](https://github.com/arepresas/repterm/issues/73)) ([#97](https://github.com/arepresas/repterm/issues/97)) ([fd73c11](https://github.com/arepresas/repterm/commit/fd73c11a5705501d60d6af1cdc6785e6c955e458))


### Bug Fixes

* **ci:** poll todo on issue events, document schedule limits ([#104](https://github.com/arepresas/repterm/issues/104)) ([64823b3](https://github.com/arepresas/repterm/commit/64823b3c8e7520abaf048ba02a88a2cdf5a9c6e2))
* **ci:** restore agent review on public repo PRs ([#100](https://github.com/arepresas/repterm/issues/100)) ([3c0d069](https://github.com/arepresas/repterm/commit/3c0d069a02196294ae0bc4c425bea59baab68565))
* **llm:** new tab inherits open ai chat instead of starting in terminal mode ([#102](https://github.com/arepresas/repterm/issues/102)) ([#105](https://github.com/arepresas/repterm/issues/105)) ([9a2d447](https://github.com/arepresas/repterm/commit/9a2d4478b174a58d91eda1b3f6a6afb693cbd7bf))

## [0.5.0](https://github.com/arepresas/repterm/compare/v0.4.0...v0.5.0) (2026-12-03)


### Features

* **ci:** wire agent helpers into todo and janitor ([#95](https://github.com/arepresas/repterm/issues/95)) ([ed0d380](https://github.com/arepresas/repterm/commit/ed0d3809210776cca0e276ea4b56f6c9ac35550d))


### Bug Fixes

* **ci:** address review pipefail and smoke hardening ([ec6c22c](https://github.com/arepresas/repterm/commit/ec6c22ccb86983366bd6bf0bcd9169b749d312b7))
* **ci:** bound proxy checks and prove tool auth ([09e53ef](https://github.com/arepresas/repterm/commit/09e53ef2c64c79a7de3977590a9ebaf581b799b3))
* **ci:** only auto-fix open PRs at the reviewed commit ([deeb861](https://github.com/arepresas/repterm/commit/deeb8616bc517610b5f6226bfe76ad9af892d286))
* **ci:** pass opencode prompt via file to avoid E2BIG ([c76786a](https://github.com/arepresas/repterm/commit/c76786a8951e482fc495f5702096e93fb70e4349))
* **ci:** resolve PR number from workflow_run payload ([9d12ab7](https://github.com/arepresas/repterm/commit/9d12ab77fcd490222f7c38712770d4c61c9952ac))
* resolve issue 47 ([69f7894](https://github.com/arepresas/repterm/commit/69f789451779c3fd5102dd8b70263dd85c0c531a))
* resolve issue 48 ([99e7913](https://github.com/arepresas/repterm/commit/99e79131378715f89cd4d4e271d54f3d287d23cd))
* resolve issue 49 ([b221498](https://github.com/arepresas/repterm/commit/b22149839a79deed6df5592284d0ca51b2a1d3d2))
* resolve issue 50 ([9ca452e](https://github.com/arepresas/repterm/commit/9ca452ed6a2290d5ddaaadd7b5e710877f8eba23))
* resolve issue 51 ([3bff427](https://github.com/arepresas/repterm/commit/3bff4274b8712cd4b2da37d22b3d5d8cbee7e60a))
* resolve issue 62 ([6afb29c](https://github.com/arepresas/repterm/commit/6afb29c5cd5fc82d442a91bc4293d289be9ef4d0))
* resolve issue 65 ([#90](https://github.com/arepresas/repterm/issues/90)) ([ff32e98](https://github.com/arepresas/repterm/commit/ff32e9830863b833fba6c252b17405ac0fdeddc7))
* resolve issue 69 ([#89](https://github.com/arepresas/repterm/issues/89)) ([9cdb9fc](https://github.com/arepresas/repterm/commit/9cdb9fcb2be02026377aef54d2e4c29877292bea))
* resolve issue 76 ([#93](https://github.com/arepresas/repterm/issues/93)) ([4b7de75](https://github.com/arepresas/repterm/commit/4b7de75bd27ca010c30c412433fbe7cc5bb56e17))
* resolve issue 77 ([#88](https://github.com/arepresas/repterm/issues/88)) ([4651f91](https://github.com/arepresas/repterm/commit/4651f91395182a15c514b9cfada65967d97bc7c4))

## [0.4.0](https://github.com/arepresas/repterm/compare/v0.3.3...v0.4.0) (2026-12-01)


### Features

* **app:** add session info footer ([9d9bdaf](https://github.com/arepresas/repterm/commit/9d9bdaf4e830039a5c3c9345d14e4609108f6b58))
* **ci:** add agent fix-review loop ([#52](https://github.com/arepresas/repterm/issues/52)) ([f120bd9](https://github.com/arepresas/repterm/commit/f120bd9984feed2339a6a31211fc7e16646151e0))
* **ci:** polling Todo every 15m with In progress to In review ([5612e2e](https://github.com/arepresas/repterm/commit/5612e2e889e287d9bfa7c46b893efbac54b8784c))
* **ci:** pr review with deepseek v4.1 flash ([82dc985](https://github.com/arepresas/repterm/commit/82dc985d641aba3b0561b2dc4f4d402827b05105))
* **github:** add todo label agent with DeepSeek V4.1 Flash ([#38](https://github.com/arepresas/repterm/issues/38)) ([fae8c93](https://github.com/arepresas/repterm/commit/fae8c9399087f129c89ac76ba72f7c34ef6b4823))


### Bug Fixes

* **ci:** drop concurrency queue in agent-todo schedule ([#54](https://github.com/arepresas/repterm/issues/54)) ([36a6fa7](https://github.com/arepresas/repterm/commit/36a6fa75524b44fe7bdc2101275dc7ee16ce4b63))
* **ci:** harden agent token handling and document agent rules ([#44](https://github.com/arepresas/repterm/issues/44)) ([c53c56f](https://github.com/arepresas/repterm/commit/c53c56f6f34ceaae8791f2bb2a3b4b12d3a46ad5))
* **ci:** use literal temp path in workflow env ([111cc34](https://github.com/arepresas/repterm/commit/111cc34d5b8c1367daedcde19cf49e761e0ddae7))
* resolve issue 45 ([53ac72c](https://github.com/arepresas/repterm/commit/53ac72cbcdbf1e9c774bc5830d4385371347055e))

## [0.3.3](https://github.com/arepresas/repterm/compare/v0.3.2...v0.3.3) (2026-11-27)


### Bug Fixes

* restore Ctrl+U and finish English-only content ([fcca87f](https://github.com/arepresas/repterm/commit/fcca87f57997e484b07155a7d0a0052c6b93daeb))

## [0.3.2](https://github.com/arepresas/repterm/compare/v0.3.1...v0.3.2) (2026-11-26)


### Bug Fixes

* **terminal:** support ctrl+v and ctrl+shift+v paste ([c480d3d](https://github.com/arepresas/repterm/commit/c480d3d1b7ece9f88b4bf0716dcabc5c563801bd))

## [0.3.1](https://github.com/arepresas/repterm/compare/v0.3.0...v0.3.1) (2026-11-25)


### Bug Fixes

* **app:** support ctrl+v and ctrl+shift+v paste ([ad57dad](https://github.com/arepresas/repterm/commit/ad57dadf6e9283ed3eca564795e99ad353c4fc98))

## [0.3.0](https://github.com/arepresas/repterm/compare/v0.2.0...v0.3.0) (2026-11-25)


### Features

* **ci:** add desktop entry and icon to deb ([aece862](https://github.com/arepresas/repterm/commit/aece862f181d1cf64f03d3036a219200e4199cc3))

## [0.2.0](https://github.com/arepresas/repterm/compare/v0.1.5...v0.2.0) (2026-11-24)


### Features

* selectable text, automatic copy and English UI ([#27](https://github.com/arepresas/repterm/issues/27)) ([c799f52](https://github.com/arepresas/repterm/commit/c799f52e89d0c7dc032da76bc97bfbe8515c552f))

## [0.1.5](https://github.com/arepresas/repterm/compare/v0.1.4...v0.1.5) (2026-11-24)


### Bug Fixes

* require and launch zsh in the Debian package ([#25](https://github.com/arepresas/repterm/issues/25)) ([63639d9](https://github.com/arepresas/repterm/commit/63639d94d6b9af6d102f267634e2d8f1558661e6))

## [0.1.4](https://github.com/arepresas/repterm/compare/v0.1.3...v0.1.4) (2026-11-24)


### Bug Fixes

* **release:** ignore staging dirs in asset upload ([3fc0d10](https://github.com/arepresas/repterm/commit/3fc0d104bb8b6294cb706977cc063c0193dfcca3))

## [0.1.3](https://github.com/arepresas/repterm/compare/v0.1.2...v0.1.3) (2026-11-24)


### Bug Fixes

* **shell:** set TERM for GUI launches ([4bfbe64](https://github.com/arepresas/repterm/commit/4bfbe64853d337cf9a5fd5f4c88c882ae45ec6f3))

## [0.1.2](https://github.com/arepresas/repterm/compare/v0.1.1...v0.1.2) (2026-11-24)


### Bug Fixes

* upload release assets and prefer GL on Linux ([ae27e15](https://github.com/arepresas/repterm/commit/ae27e15c4b744fd58fb39f60914c2d9339ca2b78))

## [0.1.1](https://github.com/arepresas/repterm/compare/v0.1.0...v0.1.1) (2026-11-24)


### Bug Fixes

* **deps:** unify windows crate to 0.62.2 for Windows builds ([c869e9a](https://github.com/arepresas/repterm/commit/c869e9ac13291deb1d947a7939e630463bf4b156))

## 0.1.0 (2026-11-24)


### Features

* add git status, branch picker and diff panel ([2284f7a](https://github.com/arepresas/repterm/commit/2284f7a32958ec3357f8ef5e5911d3cd43df37d5))
* add scoped filesystem tools and inline agent UX ([71d6739](https://github.com/arepresas/repterm/commit/71d673931b73904bc1bebaec0e474408c2354db3))

## [unreleased]

### Added

- Initial changelog. Future releases are generated by release-please from Conventional Commits.
