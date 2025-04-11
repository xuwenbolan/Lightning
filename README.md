# Lightning

Lighting is a peer-to-peer file sharing service that can enable user to share files quickly and easily. The files that are shared directly transferred from one device to another without any intermediate server. The application is built using [WebRTC](https://webrtc.org/) and [Websockets](https://developer.mozilla.org/en-US/docs/web/API/WebSocket).

## Features

- No file size limit ♾️
- No registration required 🤖
- End-to-end encryption 🔒
- Cross-platform support 🤝
- Fast file transfer 🚀

## How it works?

我想实现一个基于go语言的webrtc和websocket开发的p2p文件传输程序，它前后端分离：

### 前端

主要功能：

- 显示文件的传输进度
- 与后端进行通讯，传输数据

### 后端

主要功能：

- 文件的传输
- 文件的压缩
- webrtc和websocket通讯
- 加密传输
- 识别输入地址是文件还是文件夹
- 如果是文件夹执行压缩再传输

### 流程

1. 当用户如果鼠标右键某个文件或文件夹，选中该程序(Lightning)，程序启动，获取到该文件地址
2. 先生成和服务器进行通讯，获取房间id，并生成链接
3. 用户打开链接并和程序进行配对通讯
4. 如果成功，则判断获取到的地址是文件还是文件夹
5. 如果是文件，则直接通过webrtc传输
6. 如果是文件夹，则边压缩边传输
7. 传输结束则结束程序

### 程序功能

- 支持自动更新
- 完善的log记录

## TODO

- [ ] 完成对文件夹的压缩传输
- [ ] 添加自动复制到粘贴板或自动打开浏览器
- [ ] 优化更新逻辑
- [ ] 加密传输
- [ ] 继续优化
