JoyCon*.png 来自 EasyCon 项目（GNU GPL v3）。
上游：https://github.com/EasyConNS/EasyCon
原始资源路径：third_party/EasyCon/src/EasyCon2.Avalonia.Core/VPad/Resources/
完整 EasyCon 资源已归档在本地 Git 分支 `archive/easycon`，主线仅保留兼容性参考源码和许可证。
许可证：third_party/EasyCon/LICENSE
归档来源树对象：4100f76a528db4926004c11b695d4fb2333caa4b
JoyCon.png 依本项目 PySide6 旧版将 RGB 各分量均不小于 253 的像素清透；随后把外缘残留的白底抗锯齿灰像素
（从透明区起向内单调变暗、止于纯黑轮廓的中性灰）还原为纯黑加透明度 α = 255 − 灰度，白底合成与原图一致，
其他底色上不再出现白边。肩键图层逐字节保留。
controller_bg.png 沿用本项目 archive/pyside6:src/auto_bdsp_rng/ui/controller_bg.png 的原图。
