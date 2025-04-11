// lightning/log/logger/logger.go
package logger

import (
	"fmt"
	"log"
	"os"
	"path/filepath"
	"sync"
	"time"

	"go.uber.org/zap"
	"go.uber.org/zap/zapcore"
)

func getLogFilePath() string {
	// 获取程序自身的绝对路径
	exePath, err := os.Executable()
	if err != nil {
		log.Fatalf("无法获取可执行文件路径: %v", err)
	}

	// 获取程序所在目录
	exeDir := filepath.Dir(exePath)

	// 拼接日志文件路径
	return filepath.Join(exeDir, "Lightning.log")
}

// Debug < Info < Warn < Error < DPanic < Panic < Fatal

// Log 是全局可访问的、已初始化的 Zap Logger 实例。
// 在调用 Init() 之前，它是一个不执行任何操作的 Nop Logger。
var Log *zap.Logger = zap.NewNop()

var once sync.Once // 用于确保初始化只执行一次
var logFilePath = getLogFilePath()

// Init 初始化全局 Logger。
// 配置为同时输出到控制台（Info级别及以上，带颜色）和文件（Debug级别及以上，JSON格式）。
// 多次调用此函数是安全的，但只有第一次调用会生效。
// 返回初始化过程中可能发生的错误（例如无法打开日志文件）。
func Init() error {
	var err error // 用于捕获 once.Do 内部的错误

	once.Do(func() {
		// --- 配置 Encoder ---

		// --- 自定义时间格式 (仅用于控制台) ---
		customTimeFormat := "2006-01-02 15:04:05"
		customTimeEncoder := func(t time.Time, enc zapcore.PrimitiveArrayEncoder) {
			enc.AppendString(t.Format(customTimeFormat))
		}

		// 控制台输出使用易读的格式
		consoleEncoderCfg := zap.NewDevelopmentEncoderConfig()
		consoleEncoderCfg.EncodeLevel = zapcore.CapitalColorLevelEncoder // 带颜色的级别
		consoleEncoderCfg.EncodeTime = customTimeEncoder                 // 自定义时间格式
		consoleEncoderCfg.CallerKey = ""                                 // <--- 设置为空字符串，则不输出 Caller
		consoleEncoder := zapcore.NewConsoleEncoder(consoleEncoderCfg)

		// 文件输出使用 JSON 格式，方便机器解析
		fileEncoderCfg := zap.NewProductionEncoderConfig()
		fileEncoderCfg.EncodeTime = customTimeEncoder // 自定义时间格式
		fileEncoder := zapcore.NewJSONEncoder(fileEncoderCfg)

		// --- 配置 WriteSyncer (输出目标) ---
		// 控制台输出到 Stderr (加锁保证并发安全)
		consoleDebugging := zapcore.Lock(os.Stderr)

		// 文件输出
		var logFile *os.File
		logFile, err = os.OpenFile(logFilePath, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0664)
		if err != nil {
			// 如果无法打开日志文件，则无法继续初始化，记录错误并退出 once.Do
			fmt.Fprintf(os.Stderr, "FATAL: Failed to open log file %s: %v\n", logFilePath, err)
			// 保持 Log 为 Nop Logger，并让外部调用者知道 Init 失败了
			return
		}
		// 注意：logFile 没有明确的 Close() 调用。Zap 的 Sync() 只负责刷新缓冲区。
		// 对于需要日志轮转或更严格资源管理的场景，推荐使用 lumberjack。
		fileWriting := zapcore.AddSync(logFile)

		// --- 创建 Core (组合 Encoder, WriteSyncer, Level) ---
		// 控制台 Core: 只记录 Info 级别及以上的日志
		consoleCore := zapcore.NewCore(consoleEncoder, consoleDebugging, zap.NewAtomicLevelAt(zap.InfoLevel))

		// 文件 Core: 记录 Debug 级别及以上的日志 (记录更详细的信息到文件)
		fileCore := zapcore.NewCore(fileEncoder, fileWriting, zap.NewAtomicLevelAt(zap.DebugLevel))

		// --- 组合多个 Core ---
		// 使用 zapcore.NewTee 将多个 Core 组合起来
		// 日志会同时尝试写入所有 Core，但每个 Core 会根据自己的 Level 设置决定是否写入
		teeCore := zapcore.NewTee(consoleCore, fileCore)

		// --- 创建 Logger ---
		// 使用 zap.New 创建 logger 实例
		// zap.AddCaller() 添加调用文件和行号信息
		// zap.AddCallerSkip(1) 调整调用栈，使 Caller 指向 logger.Log 的调用处
		// zap.AddStacktrace(zapcore.ErrorLevel) 在 Error 级别及以上的日志中自动添加堆栈跟踪
		logger := zap.New(teeCore, zap.AddCaller(), zap.AddCallerSkip(1), zap.AddStacktrace(zapcore.ErrorLevel))

		// 将初始化好的 logger 赋值给全局变量 Log
		Log = logger

		// 初始化成功后，可以记录一条信息
		Log.Debug("Zap logger initialized successfully.", zap.String("logFile", logFilePath))

		// 移除错误的 'Log = logger'
	})

	// 返回在 once.Do 执行期间可能发生的错误（如此处的 文件打开错误）
	return err
}

// Sync 刷新所有缓冲区的日志条目。
// 在程序退出前调用此方法很重要。
func Sync() error {
	if Log != nil {
		return Log.Sync()
	}
	return nil
}
